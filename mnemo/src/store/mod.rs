//! The Mnemo database — ties the storage engine and the memory model together.
//!
//! Layout of a populated file:
//!
//! ```text
//!   page 0           : Header (unencrypted)
//!   pages 1..W       : write-ahead log region
//!   pages W..        : encrypted record runs + catalog runs + index +
//!                      snapshot manifest (append-only)
//! ```
//!
//! Durability is provided by a **write-ahead log** ([`crate::wal`]). A `flush`
//! is one transaction: record data pages are written copy-on-write to fresh
//! pages, then the new catalog, ANN index, and header are logged to the WAL
//! and committed with a single fsync. A checkpoint then folds the WAL into the
//! home pages. A crash before the commit leaves the previous state intact; a
//! crash after it is repaired by replaying the WAL on open.
//!
//! Because pages are only ever appended, every past transaction's runs survive
//! on disk. Each flush also appends an entry to a **snapshot manifest**, so
//! [`Mnemo::restore_to`] can reinstate any past state. Stale pages — and the
//! history along with them — are reclaimed by [`Mnemo::compact_file`].

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use fs4::fs_std::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ulid::Ulid;

use crate::crypto::{self, KdfParams, SecretKind};
use crate::embed::{self, Embedder};
use crate::error::{MnemoError, Result};
use crate::format::{
    Header, RunPtr, FLAG_ENCRYPTED, PAGE_SIZE, PAYLOAD, VERSION, VERSION_V9, WRAPPED_DEK_LEN,
};
use crate::freelist::FreeList;
use crate::index::{IndexConfig, IndexInfo, IndexOp, IvfPqIndex};
#[cfg(feature = "dev-hooks")]
use crate::keyslot::KeySlot as KeySlotEntry;
use crate::keyslot::KeySlotRun;
use crate::memory::{
    self, status as essence_status, CommitBatch, CommitReport, EssenceOp, EssenceOpKind,
    EssenceScope, EssenceSection, ExportedTurn, Filter, FilterTerm, IngestReport, KeyScope, Memory,
    MemoryPatch, MemoryType, Metric, Scope, ScoreWeights, ThreadTurn, TurnPolicy, WriteOutcome,
    CONTINUATION_TIMELINE_ENTRIES, ESSENCE_DEFAULT_RENDER_BYTES, ESSENCE_TRANSITIONS,
    MNEMO_META_CONTINUES, MNEMO_META_FOLDED_TURN_IDS, MNEMO_META_INVALID_AT, MNEMO_META_KEY,
    MNEMO_META_KIND, MNEMO_META_KIND_COMMIT_EVENT, MNEMO_META_KIND_ESSENCE,
    MNEMO_META_KIND_THREAD_LINK, MNEMO_META_KIND_TURN, MNEMO_META_LENGTH, MNEMO_META_MARKERS_ONLY,
    MNEMO_META_PART, MNEMO_META_REFS, MNEMO_META_ROLE, MNEMO_META_SECTION, MNEMO_META_SEQ,
    MNEMO_META_SHA256, MNEMO_META_STATUS, MNEMO_META_STATUS_HISTORY, MNEMO_META_SUPERSEDED_BY,
    MNEMO_META_SUPERSEDES, MNEMO_META_THREAD, MNEMO_META_TURN_ID, MNEMO_META_UPDATED_AT,
    THREAD_TOOL_RESULT_TRUNCATE_BYTES, THREAD_TURN_CHUNK_BYTES,
};
pub(crate) use crate::memory::{
    is_caller_key, is_coordination, MNEMO_META_ACKED_AT, MNEMO_META_AUTHOR,
    MNEMO_META_CONVERSATION, MNEMO_META_DEFAULT_AGENT, MNEMO_META_DELIVERY, MNEMO_META_FROM,
    MNEMO_META_HOPS, MNEMO_META_TO,
};
pub(crate) use crate::memory::{
    is_tombstone, HLC_AHEAD_NOTICE_MS, HLC_PREV_KEEP, MNEMO_META_DELETED_AT, MNEMO_META_HLC,
    MNEMO_META_HLC_PREV, MNEMO_META_HLC_SINCE, MNEMO_META_KIND_TOMBSTONE, MNEMO_META_TOMBSTONE_KEY,
    MNEMO_META_TOMBSTONE_OF, MNEMO_META_TOMBSTONE_OWNER, MNEMO_META_TOMBSTONE_THREAD,
    MNEMO_META_TOMBSTONE_TURN, MNEMO_META_VER,
};
use crate::pager::{LockedFile, Pager};
use crate::result_cache::{
    self, BatchState, CacheBudget, CacheDirectoryEntry, CacheEntry, CacheFlushPolicy, CachePutOpts,
    CacheStats, CachedValue, CounterState, DirectoryIndex, SemanticCachePutOpts,
};
use crate::text;
use crate::veccol;
use crate::wal;
pub use consolidate::{
    ConsolidateGather, ConsolidateOptions, ConsolidateOrient, ConsolidatePacket,
    ConsolidateStaleItem, ConsolidateThreadCandidate, DEFAULT_CONSOLIDATE_BUDGET_BYTES,
};
pub use coordination::{
    slug_of, AgentSnapshot, Alive, Claim, ClaimOutcome, ClaimStatus, CoordinationSnapshot,
    FindingsSnapshot, InboxSnapshot, KindCounts, Message, MessageSummary, MilestoneSummary,
    NewWork, Presence, SnapshotBrainStats, SnapshotSyncSummary, Stale, Task, TaskClaim, TaskLost,
    TaskOutcome, TaskSpec, TaskStatusCounts, TaskSummary, TaskTaken, TasksSnapshot, WaiterInfo,
    Wake, WakeItems, WakePauseInfo, UNKEYED_STALE_SECS,
};
pub use dedupe::{
    DedupeApplyReport, DedupeOptions, DuplicatePair, DEFAULT_DEDUPE_COSINE_THRESHOLD,
    DEFAULT_DEDUPE_JACCARD_THRESHOLD,
};
pub use doctor::{DoctorCheck, DoctorOptions, DoctorReport, DoctorStatus};
pub use findings::{valid_finding_id, Finding, FindingFilter, FindingSpec};
pub use links::{
    CanonicalLinkCheck, CanonicalLinkRecord, CanonicalLinkStatState, CanonicalLinkStatus,
    CanonicalLinkVerifyState, CANONICAL_HASH_MAX_BYTES, MNEMO_META_KIND_CANONICAL_LINK,
};
pub use pinned::{
    PinnedItem, PinnedReport, PinnedScopeSummary, DEFAULT_PINNED_BUDGET, PINNED_ISSUE_BYTES,
    PINNED_WARN_BYTES,
};
pub use provenance::brief_from_export;
pub use snapshots::{SnapshotDiff, SnapshotDiffEntry, SnapshotDiffKind};
pub use threads::{
    ThreadReadResult, ThreadReadTurn, ThreadSearchHit, ThreadSearchRequest, ThreadSummary,
    TurnContextSnippet, MAX_THREAD_SEARCH_CONTEXT_TURNS, THREAD_CONTEXT_SNIPPET_MAX_BYTES,
};

mod ann;
mod backup;
mod cache_api;
mod catchup;
mod consolidate;
mod continuation;
mod crud;
mod dedupe;
mod doctor;
mod essence;
pub(crate) use essence::format_unix_date;
mod coordination;
mod findings;
mod flush;
#[cfg(test)]
mod header_graft_tests;
// HOOKS-1: the hidden test hooks exist only in test, bench and example
// builds (the `dev-hooks` feature), never in a release build.
#[cfg(feature = "dev-hooks")]
mod hooks;
mod keyed;
mod links;
mod load;
mod maintenance;
mod merge;
mod open;
mod pinned;
pub(crate) mod policy;
mod provenance;
mod recall;
mod records;
mod shared;
mod snapshots;
mod sync_import;
mod sync_ops;
mod threads;
use crud::*;
use essence::*;
use load::*;
pub(crate) use load::{is_file_at, is_lock_conflict};
pub(crate) use maintenance::{create_temp, remove_dead_temps};
pub(crate) use open::wal_header_salts;
pub use recall::{calibrate_bm25_fallback, FEDERATED_BM25_CAP, FEDERATED_BM25_K};
pub(crate) use records::plain_record;
use records::*;
pub use shared::SharedMnemo;
pub use sync_import::{
    SequenceGap, SyncFolderOptions, SyncFolderReport, SyncImportOptions, SyncImportReport,
    SyncKeptKey, SyncStatusReport,
};
pub use sync_ops::{
    ExportedEnvelopeInfo, SyncCloneOptions, SyncCloneReport, SyncExportOptions, SyncExportReport,
    SyncInitOptions, SyncInitReport, SyncNewReplicaOptions, SyncReplicaReport, SyncSince,
};

/// Default initial size of the write-ahead log region, in pages (64 KiB).
/// The region grows automatically when a transaction's control plane outgrows
/// it, so this is a *floor* on the fresh-file footprint, not a cap on
/// transaction size. Was 64 pages (512 KiB) in v0.1.0 — lowered because that
/// reservation dominated small-file size (~62% of a 31-memory dogfood file).
const DEFAULT_WAL_PAGES: u64 = 8;

/// Hard floor on the WAL reservation. A single header-page flush already
/// needs one full DATA frame plus a COMMIT frame; two pages are the bare
/// minimum that lets the first transaction commit without immediate growth.
const MIN_WAL_PAGES: u64 = 2;

/// Default cap on retained snapshot manifest entries. Each `flush` appends
/// one entry; without a cap, long-running processes accumulate entries
/// forever, growing per-flush manifest-serialize cost as O(total flushes)
/// and the manifest run size on disk in lockstep. 256 keeps roughly a
/// week of hourly snapshots while staying tiny (256 × ~82 bytes ≈ 21 KiB
/// of manifest). Set `MnemoConfig::max_snapshots = 0` to disable the cap.
pub const DEFAULT_MAX_SNAPSHOTS: usize = 256;

/// PERF-1: the ANN index is derived data, so `flush` persists it only every
/// this many commits that changed it (or see
/// [`INDEX_PERSIST_EVERY_CHANGES`], [`Mnemo::flush_index`], [`Mnemo::close`]).
/// Between persists, only the catalog is rewritten.
pub const INDEX_PERSIST_EVERY_COMMITS: u32 = 64;

/// PERF-1: …or once this many vectors were added, changed or removed since
/// the last persist. Records written after the persisted index are
/// re-assigned when the index is next loaded, so this bounds that work.
pub const INDEX_PERSIST_EVERY_CHANGES: usize = 1_000;

/// FMT-9d: default weight ε of the normalised BM25 score in hybrid recall
/// (`relevance = similarity + ε · bm25 / max bm25`).
pub const DEFAULT_KEYWORD_WEIGHT: f32 = 0.5;

/// 12.3 step 4 (v0.15): default weight of the BM25 score when it comes from
/// a recall's own text (hybrid by default, no keywords given). Lower than
/// [`DEFAULT_KEYWORD_WEIGHT`] because a question's common words ("how",
/// "the") match unrelated memories: on this project's brain at 0.5 a memory
/// with similarity 0.18 came second on "how releases are approved"; at 0.25
/// the right fact led all three DOGFOOD-0 questions with no such intruder
/// (`docs/design/12.3-retrieval.md`, section 5).
pub const DEFAULT_TEXT_KEYWORD_WEIGHT: f32 = 0.25;

/// FMT-9b: default [`Mnemo::set_vector_cache_budget`]: the fp16 vector
/// column stays resident while it fits (100K × 384 dims is about 77 MB) and
/// is read through the page cache above it. PLANNER-A, 2026-11-07.
pub const DEFAULT_VECTOR_CACHE_BUDGET: usize = 96 * 1024 * 1024;

/// FMT-9b: below this many facts a v9 file has no ANN index: an exact
/// fp16 scan of 20K × 384 dims is about a millisecond, and the IVF+PQ
/// codebook alone would cost more disk than it saves time.
pub const V9_ANN_MIN_FACTS: usize = 20_000;

/// FMT-9f (PLANNER-A, 2026-11-08): on v9 an unpinned recall reranks at
/// least this many candidates per requested hit (500 for `top_k` 10), or
/// the index's own auto depth when that's deeper (above 100K). The v9
/// index is trained on fp16-rounded vectors, and at 20K–50K the auto
/// depth (×10–×25) lost up to 0.03 recall@10 against v8; ×50 is within
/// 0.005 at every measured tier. v8 is unchanged.
pub const V9_RERANK_PER_HIT: usize = 50;

/// FMT-9c: page runs longer than this are written copy-on-write straight
/// to their home pages (and fsynced) before the commit, instead of through
/// the WAL, on v9. The WAL then carries only the header and small runs, so
/// it stays at its 64 KiB default instead of growing to the largest
/// catalog or index (26 MB at 100K on v8). Safe for the same reason data
/// pages are: the pages come from the tail or from quarantined free runs,
/// so nothing committed references them until the header flips.
const V9_WAL_RUN_MAX_PAGES: u64 = 2;

/// FMT-9c: snapshot retention on v9: the newest 16 snapshots, plus
/// time-bucketed older snapshots (1/hour within 24 h, 1/day within 7 d,
/// 1/week within 30 d), with retained snapshots never pinning more than
/// a quarter of the file (past that, the oldest go first, whatever their
/// age). `set_max_snapshots` changes the count.
pub const V9_DEFAULT_MAX_SNAPSHOTS: usize = 16;
const V9_SNAPSHOT_KEEP_SECS: i64 = 24 * 3600;
const V9_SNAPSHOT_DAILY_SECS: i64 = 7 * 24 * 3600;
const V9_SNAPSHOT_WEEKLY_SECS: i64 = 30 * 24 * 3600;
/// FMT-9c: the pin cap never drops below 128 pages (1 MiB).
const V9_PIN_FLOOR_PAGES: u64 = 128;

/// Policy for pruning unpinned v9 snapshots beyond `max_snapshots` on flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SnapshotRetention {
    /// Time-Machine-style time-bucketed retention (default since v0.33.0):
    /// keeps the newest `max_snapshots` dense, then thins older snapshots to
    /// at most 1 per UTC hour within 24 hours, 1 per UTC day within 7 days,
    /// and 1 per UTC week within 30 days — always preserving the latest
    /// snapshot and respecting the 25% live-page pin cap.
    #[default]
    TimeBucketed,
    /// Legacy fixed-window retention (pre-v0.33.0): keeps the newest
    /// `max_snapshots` plus every snapshot from the last 24 hours, bounded by
    /// the 25% live-page pin cap.
    FixedWindow,
}

/// FMT-9d: the layout byte at the start of a v9 ANN index run. A reader
/// treats an unknown layout as no index, so a new layout ships without a
/// format bump. Every new base run is written in this one: since PERF-2
/// (v0.19.0), layout 2, the index as flat partition-major arrays
/// (`IvfPqIndex::write_layout2`). v0.18 and older read layout 2 as no
/// index, and recall exactly.
const V9_INDEX_LAYOUT: u8 = 2;

/// FMT-9d: layout 1, the whole IVF+PQ index as one msgpack value (v0.13 to
/// v0.18). Still read; rewritten as layout 2 with the next base run.
const V9_INDEX_LAYOUT_MSGPACK: u8 = 1;

/// FMT-9b: how many sparse vector pages one commit folds into its new
/// pages (the vacuum). Bounded so a commit's cost stays bounded.
const VACUUM_PAGES_PER_COMMIT: usize = 4;

/// FMT-9c.2: and at most this many rows moved by the vacuum per commit (a
/// moved row is a changed catalog row, so it lands in the commit's delta).
/// Pages with more live rows than this stay as they are until deletes thin
/// them out.
const VACUUM_MAX_ROWS: usize = 64;

/// FMT-9b: header flag: the file also keeps each record's float vector
/// (`MnemoConfig::store_float_vectors`).
const FLAG_FLOAT_VECTORS: u32 = 2;

/// PERF-1: when the in-memory ANN index was last persisted, and whether the
/// next flush must persist it.
#[derive(Debug, Default, Clone, Copy)]
struct IndexPersist {
    /// Persist on the next flush (build, rebuild, drop, `flush_index`,
    /// `close`, snapshot restore).
    forced: bool,
    /// Commits since the last persist that left the index dirty.
    commits: u32,
    /// Vectors added, re-assigned or removed since the last persist.
    changes: usize,
}

/// Configuration for creating a new database.
#[derive(Clone, Copy, Debug)]
pub struct MnemoConfig {
    /// Embedding dimensionality. Every stored vector must match this.
    pub dimensions: usize,
    /// Key-derivation parameters.
    pub kdf: KdfParams,
    /// Initial size of the WAL region in 8 KiB pages. Default is
    /// [`DEFAULT_WAL_PAGES`] (8 pages = 64 KiB), which keeps fresh files
    /// small; the region auto-grows when a transaction's control plane needs
    /// more space, so raising this is only a hint for the expected steady-state
    /// transaction size. Write-heavy databases that routinely flush large
    /// catalogs or ANN indexes can set this higher (e.g. 64 = 512 KiB) to
    /// avoid early grow events; tiny embedded uses can leave it at the
    /// default. Clamped to a minimum of [`MIN_WAL_PAGES`] (2 pages).
    pub wal_pages_initial: u64,
    /// Maximum number of snapshot manifest entries to retain. Each `flush`
    /// appends one entry; once the cap is hit, the *oldest* entry is dropped
    /// from the in-memory manifest before the new one is added, so the
    /// retained set is always the most-recent N. Defaults to
    /// [`DEFAULT_MAX_SNAPSHOTS`] (256). Set to `0` to disable the cap and
    /// retain every snapshot forever (the pre-v0.3 behavior).
    ///
    /// Pages referenced *only* by pruned snapshots stay on disk until the
    /// next [`Mnemo::compact_file`], which reclaims them. Point-in-time
    /// recovery via [`Mnemo::restore_to`] into a pruned `txn_id` returns
    /// [`MnemoError::NotFound`].
    ///
    /// Apply to an already-open database with [`Mnemo::set_max_snapshots`].
    pub max_snapshots: usize,
    /// The on-disk format a new file is created in. `0` (the default)
    /// means v9, the current format. `8` creates a v8 file, for tools that
    /// still need to read it with v0.10 or earlier; it's kept for one
    /// release (v0.12 makes v8 read-only). **Not a stable API.**
    #[doc(hidden)]
    pub format_version: u16,
    /// FMT-9b (v9 files only; ignored for v8): also keep each memory's
    /// full-precision vector in its record, so `get()` and `recall()`
    /// return it exactly. Off by default: a v9 file stores vectors as
    /// fp16 (about 1e-3 relative error) in the vector column, which recall
    /// scores from either way. Costs `4 × dimensions` bytes per memory.
    pub store_float_vectors: bool,
    /// Snapshot pruning policy for v9 files when `max_snapshots` uses the
    /// default cap. Defaults to [`SnapshotRetention::TimeBucketed`].
    pub snapshot_retention: SnapshotRetention,
    /// Whether archived thread turns store embedding vectors on v9 files.
    /// Defaults to `true` (semantic + lexical turn search). Set to `false`
    /// for BM25-only turns (0 vector bytes per turn while keeping exact
    /// fp16 vectors on all semantic facts and decisions).
    pub embed_turns: bool,
}

impl Default for MnemoConfig {
    fn default() -> Self {
        Self {
            dimensions: 768,
            kdf: KdfParams::secure(),
            wal_pages_initial: DEFAULT_WAL_PAGES,
            max_snapshots: DEFAULT_MAX_SNAPSHOTS,
            format_version: 0,
            store_float_vectors: false,
            snapshot_retention: SnapshotRetention::default(),
            embed_turns: true,
        }
    }
}

/// FMT-9: resolve [`MnemoConfig::format_version`] for a new file.
fn resolve_format_version(requested: u16) -> Result<u16> {
    match requested {
        // FMT-9f: new files are v9; the `MNEMO_DEV_FORMAT` switch is gone.
        0 => Ok(crate::format::DEFAULT_NEW_VERSION),
        VERSION_V9 => Ok(requested),
        // The v8 sunset (v0.13): v8 files open read-only and compact to v9;
        // no new one is created.
        v => Err(MnemoError::Invalid(format!(
            "format_version {v} is not supported for new files: new files are v9 (pass 0 or 9)"
        ))),
    }
}

/// Catalog entry: maps a memory ID to its page run on disk.
///
/// **Schema (v5+):** carries `accessed_at` and `access_count` so `recall`
/// can update access stats by mutating the catalog entry rather than
/// rewriting the entire record (Phase 2.1 of the improvement plan). The
/// values in a memory's serialized record body become a stale snapshot
/// after the first recall; [`Mnemo::read_memory`] re-populates them from
/// the catalog so consumers always see the live values.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct CatalogEntry {
    /// ULID as a raw `u128`.
    id: u128,
    start_page: u64,
    page_count: u32,
    /// Exact serialized byte length of the record.
    len: u32,
    deleted: bool,
    /// Unix seconds of the most recent recall hit (or write, for fresh entries).
    accessed_at: i64,
    /// How many times `recall` has surfaced this memory.
    access_count: u32,
    /// FMT-9: the generation the record's pages were sealed under (v9 page
    /// AAD). `0`, and left out of the encoding, on v8 files, so a v8
    /// catalog is byte-for-byte what v0.10 writes.
    #[serde(default, skip_serializing_if = "crate::format::is_zero_u64")]
    gen: u64,
    /// FMT-9b: the v9 row's tags, scoring inputs and vector location
    /// (`None`, and left out of the encoding, on v8 files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    v9: Option<RowV9>,
}

/// FMT-9b: what a v9 catalog row carries beyond the v8 fields, so recall
/// can filter and score a candidate without decrypting its record, and a
/// cold handle can select records by kind or thread.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)]
struct RowV9 {
    /// The vector column entry: page (`0` while it's waiting for the next
    /// flush), slot, and the page's generation.
    vec_page: u64,
    vec_slot: u16,
    vec_gen: u64,
    /// FMT-9b.2: the record's slot on its packed page (`start_page`), or
    /// [`REC_SPAN`] when the record owns a run of whole pages.
    rec_slot: u16,
    /// `ROW_KIND_*`.
    kind: u8,
    /// `ROW_SUPERSEDED | ROW_HAS_TTL | ROW_SHARED`.
    flags: u8,
    /// [`memory_type_code`].
    memory_type: u8,
    /// FNV-1a of `_mnemo.thread`, of the 12.1 key slot, and of `agent_id`
    /// (`0` = none). A collision only lets a non-match through to the
    /// decrypted check.
    thread_hash: u32,
    key_hash: u32,
    agent_hash: u32,
    created_at: i64,
    importance: f32,
    /// `created_at + ttl_secs` when `ROW_HAS_TTL` is set.
    expires_at: i64,
    /// FMT-9d: the row's BM25 document id (`0`: not keyword-indexed) and
    /// its token count. Live rows define which documents are live, and
    /// N and avgdl, so segments never hold lengths or tombstones.
    doc: u32,
    doc_len: u16,
}

/// FMT-9e (v0.33.0): by default thread turns (and facts `>= 256 B`) are
/// compressed at write time with per-record isolated zstd-3 (`0` seconds).
/// Call [`Mnemo::set_turn_compress_after`] with a positive value to defer
/// turn compression until turns age past that cutoff.
pub const DEFAULT_TURN_COMPRESS_AFTER_SECS: i64 = 0;
/// Frozen v4 catalog entry shape, used only by the v4→v5 migration path in
/// [`Mnemo::open`]. Its layout matches the catalog encoding written by
/// pre-v5 builds (5 positional fields). Do not change this struct.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct CatalogEntryV4 {
    id: u128,
    start_page: u64,
    page_count: u32,
    len: u32,
    deleted: bool,
}

/// Returned by [`Mnemo::prepare_for_flush`] and consumed by [`Mnemo::flush`].
/// Carries the already-serialized control-plane bytes through the prelude
/// so we don't re-serialize after the lease has been persisted.
struct FlushPrelude {
    cat_bytes: Option<Vec<u8>>,
    /// FMT-9c.2: `cat_bytes` is a delta run, not a base catalog.
    cat_delta: bool,
    /// FMT-9c.3: `idx_bytes` is an index delta run, not a whole index.
    idx_delta: bool,
    /// FMT-9d: this commit's BM25 segment, and the segments it replaces.
    bm25_seg: Option<(Vec<u8>, Option<usize>)>,
    idx_bytes: Option<Vec<u8>>,
    /// Serialized result-cache directory bytes when `dirty_cache` is
    /// set (Phase 10.1). `None` if the cache didn't change since the
    /// last flush — in that case the header keeps its current
    /// `cache_start` / `cache_pages` / `cache_len` and no fresh cache
    /// run is written.
    cache_bytes: Option<Vec<u8>>,
}

/// One entry in the append-only snapshot manifest. Because record, catalog,
/// and index pages are only ever *appended*, the runs a past flush wrote are
/// still on disk; a `Snapshot` is the set of pointers needed to reconstruct
/// the database exactly as that flush left it.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Snapshot {
    txn_id: u64,
    created_at: i64,
    catalog_start: u64,
    catalog_pages: u64,
    catalog_len: u64,
    index_start: u64,
    index_pages: u64,
    index_len: u64,
    memory_count: u64,
    /// FMT-9: generations of the catalog and index runs (v9 only; `None`,
    /// and left out of the encoding, on v8 files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gens: Option<SnapshotGens>,
}

/// FMT-9: the generations a v9 snapshot's runs were sealed under.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default)]
struct SnapshotGens {
    catalog: u64,
    index: u64,
    /// FMT-9c.2: the catalog's delta-chain head at this snapshot.
    #[serde(default)]
    delta: (u64, u64, u64, u64),
    /// FMT-9c.3: the index's delta-chain head at this snapshot.
    #[serde(default)]
    index_delta: (u64, u64, u64, u64),
    /// FMT-9d: the BM25 manifest at this snapshot.
    #[serde(default)]
    bm25: (u64, u64, u64, u64),
}

impl Snapshot {
    fn catalog_gen(&self) -> u64 {
        self.gens.map_or(0, |g| g.catalog)
    }
    fn index_gen(&self) -> u64 {
        self.gens.map_or(0, |g| g.index)
    }
    fn delta_head(&self) -> RunPtr {
        self.gens.map_or(RunPtr::default(), |g| tuple_ptr(g.delta))
    }
    fn index_delta_head(&self) -> RunPtr {
        self.gens
            .map_or(RunPtr::default(), |g| tuple_ptr(g.index_delta))
    }
}

/// A restorable point in a database's history — see [`Mnemo::snapshots`].
#[derive(Clone, Copy, Debug)]
pub struct SnapshotInfo {
    /// Id of the transaction that produced this snapshot (monotonic from 1).
    pub txn_id: u64,
    /// When the snapshot was committed (unix seconds).
    pub created_at: i64,
    /// Live memory count captured in the snapshot.
    pub memory_count: u64,
}

/// What [`Mnemo::stats`] and [`Mnemo::stats_summary`] report about restore
/// points (INSP-1, RB-001.25).
pub(super) struct RestorePoints {
    pub(super) retained: usize,
    pub(super) oldest_at: Option<i64>,
    pub(super) pinned_bytes: u64,
}

/// A retrieval request for [`Mnemo::recall`].
#[derive(Clone, Debug)]
pub struct RecallRequest {
    /// Query embedding.
    pub query: Vec<f32>,
    /// Maximum results to return.
    pub top_k: usize,
    /// Restrict to these memory types (`None` = all types).
    pub memory_types: Option<Vec<MemoryType>>,
    /// Restrict to a single agent's view: its own memories plus shared ones.
    pub agent_id: Option<String>,
    /// Similarity metric.
    pub metric: Metric,
    /// Multi-signal score weights.
    pub weights: ScoreWeights,
    /// Index override: partitions to probe (`None` = index default). Ignored
    /// when no ANN index is present.
    pub n_probe: Option<usize>,
    /// Index override: candidates to rerank (`None` = index default). Ignored
    /// when no ANN index is present.
    pub n_rerank: Option<usize>,
    /// Whether to update each result's `accessed_at` and `access_count` in
    /// the catalog. Defaults to `true`, matching pre-v5 behavior.
    ///
    /// Set to `false` for **fully read-only recall** — useful for batch
    /// scoring, dry-run scoring, or recalls run by introspection tooling
    /// (e.g. `mnemo about` consumers) where you don't want the score's own
    /// observation to perturb the database. With `false`, recall does not
    /// dirty the catalog and the next `flush` is a no-op.
    pub track_access: bool,
    /// Phase 12.6 pre-scoring filter: `session_id` + AND-ed metadata
    /// conditions applied before the candidate is scored. Default is
    /// [`Filter::default`] (no constraints). When the ANN index is on
    /// and this filter is selective enough to starve the shortlist
    /// below `top_k`, Phase 12.1's widen-then-exact-scan logic kicks
    /// in so the result still carries up to `top_k` correct hits.
    pub filter: Filter,
    /// 13a (13.5): the visibility levels recall returns: public and team by
    /// default; private only when asked ([`RecallRequest::visibility`]).
    pub visibility: crate::memory::VisibilitySet,
    /// Phase 12.8 post-scoring budget: stop adding hits once the UTF-8
    /// bytes of their `content` fields (not the serialized record
    /// body) would exceed this many bytes. `None` (default) means no
    /// budget and every hit through `top_k` is returned. If the top-1
    /// hit is already over budget it is still returned — callers that
    /// need an absolute cap should also pre-size `top_k`.
    ///
    /// Counts only the UTF-8 `content` bytes so the number is stable
    /// across the Rust / Python / CLI / MCP surfaces; the JSON or
    /// MessagePack envelope is excluded. Roughly 4 bytes per BPE
    /// token for English text — a 4 KB budget comfortably holds ~1K
    /// tokens.
    ///
    /// Observable through [`RecallResponse::truncated`]
    /// ([`Mnemo::recall_budgeted`]): `true` iff at least one scored
    /// hit was dropped by this budget, `false` otherwise.
    pub max_bytes: Option<usize>,
    /// FMT-9d (Phase 2, v9 files): **identifiers or exact terms to match**
    /// (a version, a PR number, a function name) for hybrid recall. BM25
    /// scores, divided by this query's best, are added to each candidate's
    /// similarity with weight [`RecallRequest::keyword_weight`] before the
    /// usual scoring. With an empty `query` vector
    /// ([`RecallRequest::keywords_only`]), recall is keyword-only.
    ///
    /// **Since v0.15 (12.3 step 4), a recall by text is hybrid by default:**
    /// with `keywords` `None`, the request's [`RecallRequest::text`] is
    /// used for BM25, so give keywords only for identifiers the question
    /// doesn't contain. Keywords given replace the text. **Empty keywords
    /// (`.keywords("")`) opt out:** vector-only recall. `None` on a request
    /// with no text is plain vector recall.
    pub keywords: Option<String>,
    /// 12.3 step 4 (v0.15): the query text a recall by text was built from
    /// ([`RecallRequest::from_text`] sets it). With `keywords` `None` it's
    /// also scored with BM25 on a v9 file (hybrid by default); a v8 file,
    /// which has no keyword index, ignores it.
    pub text: Option<String>,
    /// FMT-9d: weight ε of the normalised BM25 score in hybrid recall
    /// (default [`DEFAULT_KEYWORD_WEIGHT`]), for keywords given.
    pub keyword_weight: f32,
    /// 12.3 step 4 (v0.15): the weight when BM25 scores the request's
    /// [`RecallRequest::text`] (no keywords given); default
    /// [`DEFAULT_TEXT_KEYWORD_WEIGHT`].
    pub text_keyword_weight: f32,
    /// FMT-9d: BM25 term-frequency saturation `k1` (default 1.2).
    pub bm25_k1: f32,
    /// FMT-9d: BM25 length normalisation `b` (default 0.75).
    pub bm25_b: f32,
    /// v0.26.0 (`REV-031.3`): when `true`, strictly return live, active,
    /// confirmed `[Fact]` records only (`_mnemo.confirmed_at` present, not
    /// superseded, not expired/stale).
    pub confirmed_only: bool,
}

impl RecallRequest {
    /// A request with sensible defaults for a query embedding.
    pub fn new(query: Vec<f32>) -> Self {
        Self {
            query,
            top_k: 10,
            memory_types: None,
            agent_id: None,
            metric: Metric::Cosine,
            weights: ScoreWeights::default(),
            n_probe: None,
            n_rerank: None,
            track_access: true,
            filter: Filter::default(),
            visibility: crate::memory::VisibilitySet::DEFAULT,
            max_bytes: None,
            keywords: None,
            text: None,
            keyword_weight: DEFAULT_KEYWORD_WEIGHT,
            text_keyword_weight: DEFAULT_TEXT_KEYWORD_WEIGHT,
            bm25_k1: 1.2,
            bm25_b: 0.75,
            confirmed_only: false,
        }
    }

    /// v0.26.0 (`REV-031.3`): restrict recall strictly to live confirmed
    /// `[Fact]` records.
    pub fn confirmed_only(mut self, yes: bool) -> Self {
        self.confirmed_only = yes;
        self
    }

    /// 13a (13.5): the visibility levels to return (private records only
    /// when the set includes them).
    pub fn visibility(mut self, v: crate::memory::VisibilitySet) -> Self {
        self.visibility = v;
        self
    }

    /// FMT-9d (v9 files): a keyword-only request: BM25 over `keywords`
    /// (identifiers or exact terms), no query vector, so it works without
    /// an embedder.
    pub fn keywords_only(keywords: impl Into<String>) -> Self {
        Self::new(Vec::new()).keywords(keywords)
    }

    /// FMT-9d (v9 files): add identifiers or exact terms to match (hybrid
    /// recall). They replace the request's text for BM25; `""` opts out of
    /// keyword scoring. See the `keywords` field.
    pub fn keywords(mut self, text: impl Into<String>) -> Self {
        self.keywords = Some(text.into());
        self
    }

    /// 12.3 step 4: the weight of the text's keyword score when no keywords
    /// are given (see [`RecallRequest::text_keyword_weight`]).
    pub fn text_keyword_weight(mut self, w: f32) -> Self {
        self.text_keyword_weight = w;
        self
    }

    /// 12.3 step 4: the weight of this request's keyword score: the text's
    /// when it's the text that's scored, the keywords' otherwise.
    pub(crate) fn effective_keyword_weight(&self) -> f32 {
        if self.keywords.is_none() {
            self.text_keyword_weight
        } else {
            self.keyword_weight
        }
    }

    /// 12.3 step 4: the text BM25 scores for this request: the keywords
    /// given (none if they're empty), or else the query text on a v9 file.
    pub(crate) fn keywords_for(&self, v9: bool) -> Option<&str> {
        match self.keywords.as_deref() {
            Some(k) if k.trim().is_empty() => None,
            Some(k) => Some(k),
            None if v9 => self.text.as_deref().filter(|t| !t.trim().is_empty()),
            None => None,
        }
    }

    /// FMT-9d: the weight ε of the keyword score in hybrid recall.
    pub fn keyword_weight(mut self, w: f32) -> Self {
        self.keyword_weight = w;
        self
    }

    /// Phase 12.6: attach a pre-scoring filter. See [`Filter`] and
    /// [`FilterTerm`] for term shapes.
    pub fn filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    /// Phase 12.8: cap the total UTF-8 bytes of returned `content`
    /// fields. See [`RecallRequest::max_bytes`].
    pub fn max_bytes(mut self, n: usize) -> Self {
        self.max_bytes = Some(n);
        self
    }

    /// Build a request by embedding `query_text` with the supplied
    /// embedder (Phase 3). Since v0.15 it embeds with
    /// [`Embedder::embed_query`] and keeps the text in
    /// [`RecallRequest::text`], so the recall is hybrid by default (see
    /// [`RecallRequest::keywords`]; `.keywords("")` opts out). Otherwise the
    /// same defaults as `new`. Fails if the embedder returns an empty vector
    /// list or an embedding failure.
    pub fn from_text(embedder: &dyn Embedder, query_text: &str) -> Result<Self> {
        let mut vectors = embedder.embed_query(&[query_text])?;
        let v = vectors.pop().ok_or_else(|| {
            MnemoError::Invalid("embedder returned no vector for the query text".into())
        })?;
        Ok(Self::new(v).text(query_text))
    }

    /// 12.3 step 4: set the query text (see [`RecallRequest::text`]), for
    /// a caller that embedded it itself.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
    /// Set the result cap.
    pub fn top_k(mut self, k: usize) -> Self {
        self.top_k = k;
        self
    }
    /// Restrict to specific memory types.
    pub fn types(mut self, t: Vec<MemoryType>) -> Self {
        self.memory_types = Some(t);
        self
    }
    /// Restrict to one agent's view.
    pub fn agent(mut self, agent_id: impl Into<String>) -> Self {
        self.agent_id = Some(agent_id.into());
        self
    }
    /// Set the similarity metric (default: cosine).
    pub fn metric(mut self, metric: Metric) -> Self {
        self.metric = metric;
        self
    }
    /// Replace the multi-signal score weights.
    pub fn weights(mut self, weights: ScoreWeights) -> Self {
        self.weights = weights;
        self
    }
    /// Override the number of IVF partitions probed (accuracy/speed dial).
    pub fn n_probe(mut self, n: usize) -> Self {
        self.n_probe = Some(n);
        self
    }
    /// Override the number of candidates reranked exactly (accuracy dial).
    pub fn n_rerank(mut self, n: usize) -> Self {
        self.n_rerank = Some(n);
        self
    }
    /// Toggle whether recall updates `accessed_at` / `access_count` on
    /// the returned memories' catalog entries (default `true`). Pass
    /// `false` for a fully read-only recall — see the field doc.
    pub fn track_access(mut self, track: bool) -> Self {
        self.track_access = track;
        self
    }
}

/// One scored result from [`Mnemo::recall`].
#[derive(Clone, Debug)]
pub struct RecallResult {
    /// The retrieved memory.
    pub memory: Memory,
    /// Combined multi-signal score.
    pub score: f32,
    /// The bare similarity component (before other signals).
    pub similarity: f32,
}

/// Phase 12.8 budgeted-recall envelope returned by
/// [`Mnemo::recall_budgeted`]. Wraps the `Vec<RecallResult>` the
/// legacy [`Mnemo::recall`] returns so callers can tell whether
/// [`RecallRequest::max_bytes`] cut anything.
#[derive(Clone, Debug)]
pub struct RecallResponse {
    /// Scored hits, best first, truncated to at most `top_k` and then
    /// to fit the `max_bytes` budget if set.
    pub hits: Vec<RecallResult>,
    /// `true` iff the `max_bytes` budget dropped at least one hit
    /// that would otherwise have been returned (i.e. the result is
    /// shorter than what `top_k` alone would produce).
    pub truncated: bool,
    /// Phase 12.1 + 12.6 observability: `true` iff recall fell
    /// through to an exact scan (ANN shortlist too narrow after
    /// filtering, and the widen pass also came up short, so the
    /// index was skipped for one full-corpus pass). Monitoring on
    /// this flag is how callers detect selective-filter regressions
    /// or supersession chains outgrowing the ANN shortlist.
    pub used_exact_scan: bool,
}

/// Where a file's bytes and an open handle's heap go (P-0 device budget,
/// `examples/device_budget.rs`). **Unstable diagnostic**: fields may
/// change in any release. File figures come from the header and the
/// catalog. RAM figures are buffer capacities, with hash maps estimated
/// from their capacity; they cover the engine's main structures, not
/// every allocation, and not allocator overhead.
#[doc(hidden)]
#[derive(Clone, Debug, Default, serde::Serialize)]
#[cfg(feature = "dev-hooks")]
pub struct BudgetReport {
    pub file_bytes: u64,
    pub page_size: u64,
    /// Page 0.
    pub header_bytes: u64,
    /// Whole pages holding live records (superseded versions included).
    pub record_page_bytes: u64,
    /// Serialized bytes of those records; the rest of their pages is
    /// slack.
    pub record_payload_bytes: u64,
    /// Pages still holding soft-deleted records (reclaimed by compact).
    pub deleted_record_page_bytes: u64,
    pub catalog_run_bytes: u64,
    pub catalog_payload_bytes: u64,
    pub index_run_bytes: u64,
    pub index_payload_bytes: u64,
    /// First page of the persisted index run (0 = none).
    pub index_start_page: u64,
    pub wal_bytes: u64,
    pub snapshot_manifest_bytes: u64,
    pub cache_dir_run_bytes: u64,
    /// Everything else: superseded catalog, index and directory runs from
    /// earlier flushes, and freed pages, until the next compact.
    pub unreferenced_bytes: u64,
    pub live_records: u64,
    pub ram_catalog: u64,
    pub ram_id_map: u64,
    pub ram_ann_centroids: u64,
    pub ram_ann_codebook: u64,
    pub ram_ann_posting_ids: u64,
    pub ram_ann_posting_codes: u64,
    pub ram_ann_assignment: u64,
    pub ram_cache_dir: u64,
    pub ram_key_caches: u64,
    /// FMT-9b: the resident fp16 vector column as allocated (rows not yet
    /// touched by recall cost no physical memory).
    pub ram_vector_column: u64,
    /// Sum of the `ram_*` fields.
    pub ram_total: u64,
}

/// Summary statistics for a database.
#[derive(Clone, Debug)]
pub struct Stats {
    /// Live (non-deleted) memory count.
    pub memories: usize,
    /// Tombstoned entries awaiting compaction.
    pub deleted: usize,
    /// Embedding dimensionality.
    pub dimensions: usize,
    /// File size in bytes.
    pub file_bytes: u64,
    /// Distinct agent IDs present.
    pub agents: Vec<String>,
    /// Whether pages are encrypted (always true in v1).
    pub encrypted: bool,
    /// Creation time (unix seconds).
    pub created_at: i64,
    /// ANN index shape, if an index has been built.
    pub index: Option<IndexInfo>,
    /// Current size of the write-ahead log region, in 8 KiB pages.
    pub wal_pages: u64,
    /// Fsyncs issued by the most recent successful [`Mnemo::flush`] on
    /// this handle. `0` on a fresh handle before any flush, or when
    /// `flush()` short-circuited (nothing dirty). Phase 6 instrumentation
    /// for the Phase 11.1 write-latency work — the planner wants this
    /// before deciding whether cutting fsync count is a viable
    /// durability-preserving fix.
    pub fsyncs_last_flush: u32,
    /// FMT-9f: the file's on-disk format (`8` or `9`). Since v0.13 a v8 file
    /// opens read-only; `mnemo compact` converts it to v9.
    pub format_version: u16,
    /// MOBILE-2d: how recall scores vectors on this handle right now.
    pub recall_mode: RecallMode,
    /// INSP-1 (RB-001.25): the snapshots retained right now, each a
    /// restore point for [`Mnemo::restore_to`]. Under churn the pin cap can
    /// keep fewer than the policy's 16-and-24-hours, so this, not the
    /// policy, is what can be restored.
    pub snapshots_retained: usize,
    /// When the oldest retained snapshot was committed (unix seconds):
    /// the furthest back a restore reaches. `None` with no snapshot.
    pub oldest_restorable_at: Option<i64>,
    /// The bytes the retained snapshots keep from reuse (pages freed after
    /// the oldest one). `0` on v8, which never reuses pages.
    pub snapshot_pinned_bytes: u64,
    /// TOK-1 (v0.15): the keyword index's tokenizer: `V2` for a file v0.15
    /// created or rebuilt, `V1` for an older file until a compaction or
    /// `reembed` rebuilds it, `Mixed` after a build before v0.15 wrote to
    /// a tokenizer 2 index. `None` on v8, which has no keyword index.
    pub keyword_tokenizer: Option<crate::KeywordTokenizer>,
}

/// [`Mnemo::stats_summary`]: the cheap statistics, read from the catalog and
/// the header (v0.12.2, RB-002.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsSummary {
    /// Live (non-deleted) memory count.
    pub memories: usize,
    /// Tombstoned entries awaiting compaction.
    pub deleted: usize,
    /// Embedding dimensionality.
    pub dimensions: usize,
    /// File size in bytes.
    pub file_bytes: u64,
    /// The on-disk format, `8` or `9`.
    pub format_version: u16,
    /// Current size of the write-ahead log region, in 8 KiB pages.
    pub wal_pages: u64,
    /// Whether an IVF+PQ index exists (loaded, or persisted in the file).
    pub has_index: bool,
    /// How recall scores vectors right now.
    pub recall_mode: RecallMode,
    /// The bytes the v9 vector column needs to stay in memory: the live
    /// facts × (`2 × dimensions + 4`). Recall is `ExactResident` while the
    /// vector cache budget is at least this; `0` on v8, which has no column.
    pub vector_column_bytes: u64,
    /// INSP-1 (RB-001.25): the snapshots retained right now, each a
    /// restore point for [`Mnemo::restore_to`]. Under churn the pin cap can
    /// keep fewer than the policy's 16-and-24-hours, so this, not the
    /// policy, is what can be restored.
    pub snapshots_retained: usize,
    /// When the oldest retained snapshot was committed (unix seconds):
    /// the furthest back a restore reaches. `None` with no snapshot.
    pub oldest_restorable_at: Option<i64>,
    /// The bytes the retained snapshots keep from reuse (pages freed after
    /// the oldest one). `0` on v8, which never reuses pages.
    pub snapshot_pinned_bytes: u64,
}

/// MOBILE-2d: how recall scores vectors, from [`Mnemo::stats`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallMode {
    /// An exact scan over the fp16 vector column held in memory: a v9 file
    /// whose live facts fit [`Mnemo::set_vector_cache_budget`]. The fast
    /// path.
    ExactResident,
    /// An exact scan that reads vectors through the page cache: a v9 file
    /// whose live facts are over the budget, or a v8 file. Slower, and
    /// slower still as the file grows; raise the budget or build an index.
    ExactPaged,
    /// An IVF+PQ index shortlists the candidates
    /// ([`Mnemo::build_index`]).
    Indexed,
}

impl RecallMode {
    /// `exact_resident`, `exact_paged` or `indexed`.
    pub fn as_str(&self) -> &'static str {
        match self {
            RecallMode::ExactResident => "exact_resident",
            RecallMode::ExactPaged => "exact_paged",
            RecallMode::Indexed => "indexed",
        }
    }
}

/// The error from [`Mnemo::try_close`]: the final flush failed, and the
/// handle comes back with it, still open and still holding every write that
/// wasn't flushed.
pub struct CloseError {
    pub(super) handle: Box<Mnemo>,
    pub(super) error: MnemoError,
}

impl CloseError {
    /// Why the flush failed.
    pub fn error(&self) -> &MnemoError {
        &self.error
    }

    /// The handle, to retry [`Mnemo::flush`] or [`Mnemo::try_close`].
    pub fn into_inner(self) -> Mnemo {
        *self.handle
    }

    /// The handle and the error.
    pub fn into_parts(self) -> (Mnemo, MnemoError) {
        (*self.handle, self.error)
    }
}

impl std::fmt::Debug for CloseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloseError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for CloseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "close failed (the handle is kept): {}", self.error)
    }
}

impl std::error::Error for CloseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Options for [`Mnemo::compact_file_with_options`] and its variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompactOptions {
    /// Drop stored embedding vectors from archived thread turns during
    /// compaction, keeping BM25/keyword turn search and exact fp16 vectors
    /// on all semantic facts and decisions.
    pub drop_turn_vectors: bool,
}

impl CompactOptions {
    /// Set whether compaction drops stored vectors on archived thread turns.
    pub fn drop_turn_vectors(mut self, drop: bool) -> Self {
        self.drop_turn_vectors = drop;
        self
    }
}

/// Result of a [`Mnemo::compact_file`] run.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompactReport {
    /// Live memories before compaction.
    pub before: usize,
    /// Live memories after compaction (expired ones dropped).
    pub after: usize,
    /// Live, non-expired cache entries before compaction. FIX-1
    /// R-001.1: compaction now preserves the result cache instead of
    /// silently dropping it.
    pub cache_before: usize,
    /// Live, non-expired cache entries after compaction (tombstoned
    /// and TTL-expired ones dropped).
    pub cache_after: usize,
    /// Legacy onboarding or manifest memories that held an all-zero vector
    /// (from before the zero-vector rule) and were given the sentinel unit
    /// vector a current manifest has.
    pub zero_vector_manifests: usize,
    /// Other memories with an all-zero vector, carried unchanged: their
    /// content and recall behaviour are the same as before.
    pub zero_vector_memories: usize,
    /// v0.24.0 (`decision.turn-markers-fold`): marker-only thread turn records
    /// folded into a preceding real-text turn or collapsed into a single
    /// bounded summary record during compaction.
    pub folded_marker_turns: usize,
    /// Archived thread turns whose stored embedding vectors were dropped when
    /// compacting with [`CompactOptions::drop_turn_vectors`].
    pub dropped_turn_vectors: usize,
}

/// v0.21.0 (13.7): the secret for one input of [`Mnemo::merge_files`].
/// The output takes the first input's.
#[derive(Clone, Copy, Debug)]
pub enum MergeSecret<'a> {
    /// A passphrase.
    Passphrase(&'a str),
    /// A raw 256-bit key.
    Key(&'a [u8; crypto::KEY_LEN]),
}

impl MergeSecret<'_> {
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            MergeSecret::Passphrase(p) => p.as_bytes(),
            MergeSecret::Key(k) => &k[..],
        }
    }

    pub(crate) fn kind(&self) -> SecretKind {
        match self {
            MergeSecret::Passphrase(_) => SecretKind::Passphrase,
            MergeSecret::Key(_) => SecretKind::Key,
        }
    }
}

/// v0.21.0 (13.7): options for [`Mnemo::merge_files`].
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct MergeOptions {
    /// The time the merge takes as now, in unix milliseconds (`None`: the
    /// clock, read once). It decides only what compaction would drop
    /// (expired records, old acked messages) and the report's clock lead,
    /// so a merge with a fixed `now_ms` is a pure function of its inputs.
    pub now_ms: Option<u64>,
}

impl MergeOptions {
    /// Options with `now_ms` fixed.
    pub fn at(now_ms: u64) -> Self {
        MergeOptions {
            now_ms: Some(now_ms),
        }
    }
}

/// v0.21.0 (13.7): one of the two inputs of a merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MergeSide {
    /// The first input.
    A,
    /// The second input.
    B,
}

impl MergeSide {
    /// The other input.
    pub fn other(self) -> MergeSide {
        match self {
            MergeSide::A => MergeSide::B,
            MergeSide::B => MergeSide::A,
        }
    }

    /// `"a"` or `"b"`.
    pub fn as_str(self) -> &'static str {
        match self {
            MergeSide::A => "a",
            MergeSide::B => "b",
        }
    }
}

/// v0.21.0 (13.7): a key deleted in one input whose versions the other
/// input wrote without seeing the delete: those versions are kept.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MergeKeptKey {
    /// The key.
    pub key: String,
    /// The agent whose private slot it is (`None`: the shared slot).
    pub owner: Option<String>,
    /// The input that deleted a version of it.
    pub deleted_in: MergeSide,
    /// The other input's versions the merge kept.
    pub kept: Vec<Ulid>,
}

/// v0.21.0 (13.7): a task or finding the merge gave a new name, because
/// both inputs had a different record under its name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MergeRename {
    /// `"task"` or `"finding"`.
    pub kind: String,
    /// The name both inputs used.
    pub from: String,
    /// The name it has now (`<name>-merge-2`, ...).
    pub to: String,
    /// The record renamed.
    pub id: Ulid,
}

/// v0.21.0 (13.7): what [`Mnemo::merge_files`] did. With the inputs the
/// other way round, the report is this one mirrored (a and b swapped).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MergeReport {
    /// Records written to the output, not counting claims and presence
    /// (which come from the first input only).
    pub merged: usize,
    /// Records the output holds from the first input only (by id; conflict
    /// copies, claims and presence aren't counted).
    pub a_only: Vec<Ulid>,
    /// The same, from the second input only.
    pub b_only: Vec<Ulid>,
    /// Records both inputs held.
    pub both: usize,
    /// Conflicts, by kind: `fact` (a conflict copy), `key` (a key both
    /// inputs wrote), `essence`, `task`, `finding`.
    pub conflicts: std::collections::BTreeMap<String, usize>,
    /// The records stamped `_mnemo.merge_conflict`, conflict copies
    /// included.
    pub conflict_ids: Vec<Ulid>,
    /// Records removed because one input deleted them (a tombstone or a
    /// deleted row), and the conflict copies made of them.
    pub removed: Vec<Ulid>,
    /// Records left out as compaction leaves them out: expired, and
    /// messages acked more than 30 days ago.
    pub dropped: usize,
    /// Keys deleted in one input and written in the other.
    pub kept_keys: Vec<MergeKeptKey>,
    /// Tasks and findings renamed.
    pub renamed: Vec<MergeRename>,
    /// Task `after` cycles in the output, each as its task names.
    pub after_cycles: Vec<Vec<String>>,
    /// How far each input's largest stamp runs ahead of the merge's clock,
    /// in ms (negative: behind). Past an hour it's worth a warning.
    pub lead_ms: [i64; 2],
    /// Each input's `_mnemo.hlc_since`: deletes made before it, or by an
    /// older build, aren't known to a merge.
    pub hlc_since: [Option<u64>; 2],
    /// Tombstones the output gained for deletes an input holds only as a
    /// deleted row (an older build's, made since that copy's last
    /// compaction), so a later merge keeps them deleted (RB-020.2).
    pub older_deletes: usize,
    /// Conflict copies an input held that the output doesn't: their record
    /// was edited since the merge that made them, which settles them
    /// (RB-020.3).
    pub settled: Vec<Ulid>,
    /// What the flagged records are, where a name says more than the id
    /// (REV-019.1): `key <key>` for a key's version, `task <slug>`,
    /// `finding <id>`. Conflict copies and essence items have none.
    pub conflict_labels: std::collections::BTreeMap<Ulid, String>,
    /// Each input's claims and presence, which a merge doesn't combine: the
    /// output keeps the first input's, and [`MergeReport::merged`] doesn't
    /// count them (REV-019.2).
    pub local: [usize; 2],
}

/// v0.21.0 (13.7): an input's lead past which the merge's report warns.
pub const MERGE_LEAD_WARN_MS: i64 = 3_600_000;

/// What [`Mnemo::reembed_file`] did (12.3 step 4, v0.15).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReembedReport {
    /// Live memories embedded again: facts, superseded versions, essence
    /// items and thread turns (expired ones are dropped, as by compaction).
    pub memories: usize,
    /// Manifests kept on the sentinel vector (resized to the new width).
    pub manifests: usize,
    /// Thread links (`_mnemo.kind = "thread_link"`) kept on the sentinel
    /// vector (resized to the new width), R-008.3.
    pub thread_links: usize,
    /// Result-cache entries copied (the engine's own aren't counted).
    pub cache_entries: usize,
    /// Semantic cache entries dropped because their vector has the old
    /// width (only when the width changed).
    pub cache_dropped: usize,
    /// The identity the file recorded before, if any.
    pub from: Option<crate::EmbedderIdentity>,
    /// The identity it records now.
    pub to: crate::EmbedderIdentity,
}

/// v0.21.1 (G13): options for [`Mnemo::backup_to`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BackupOptions {
    /// How many dated copies (`mnemo-YYYY-MM-DD.mnemo`) the directory keeps,
    /// the new one included; at least 1. Default 3.
    pub keep: usize,
    /// The date the copy is named by, `YYYY-MM-DD` (`None`: today's date in
    /// UTC). The `mnemo` CLI passes the local date.
    pub date: Option<String>,
}

impl Default for BackupOptions {
    fn default() -> Self {
        BackupOptions {
            keep: 3,
            date: None,
        }
    }
}

impl BackupOptions {
    /// Keep `n` dated copies, the new one included.
    pub fn keep(mut self, n: usize) -> Self {
        self.keep = n;
        self
    }

    /// Name the copy by `date` (`YYYY-MM-DD`).
    pub fn date(mut self, date: impl Into<String>) -> Self {
        self.date = Some(date.into());
        self
    }
}

/// v0.21.1 (G13): what [`Mnemo::backup_to`] wrote, checked and removed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackupReport {
    /// The copy: `<dir>/mnemo-YYYY-MM-DD.mnemo`.
    pub path: PathBuf,
    /// Its size in bytes.
    pub bytes: u64,
    /// Records the check decrypted and decoded in the copy (as
    /// [`VerifyReport::records`] counts them).
    pub records: usize,
    /// Whether the copy replaced an earlier one of the same name (a backup
    /// taken earlier the same date).
    pub replaced: bool,
    /// The dated copies the directory keeps, newest first, the new one
    /// included.
    pub kept: Vec<PathBuf>,
    /// The older dated copies removed past `keep`.
    pub removed: Vec<PathBuf>,
}

/// What [`Mnemo::verify_report`] checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyReport {
    /// Records decrypted and decoded: live memories and cache entries (the
    /// engine's own entries aren't counted).
    pub records: usize,
    /// Live memories whose vector is all zeros (from before the zero-vector
    /// rule). They score 0.0 on every vector query.
    pub zero_vector_memories: usize,
    /// TOK-1: the keyword index's tokenizer (see
    /// [`Stats::keyword_tokenizer`]). `Mixed` is worth a compaction.
    pub keyword_tokenizer: Option<crate::KeywordTokenizer>,
}

/// RB-015.1 (v0.19.1): what [`Mnemo::verify_index`] found in the persisted
/// ANN index. The index is derived data: whatever this says, the memories
/// are intact, and `mnemo index --rebuild` writes a new index.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IndexCheck {
    /// The file has no persisted index; recall scans exactly.
    None,
    /// The index run and its delta runs decrypt and decode.
    Ok {
        /// Vectors in the index, with the delta runs applied.
        vectors: usize,
        /// Delta runs on the chain after the base run.
        delta_runs: usize,
    },
    /// The base run has a layout this build doesn't know (a newer build
    /// wrote it). Recall scans exactly; the newer build still reads it.
    UnknownLayout(u8),
    /// A run didn't decrypt or decode. Recall scans exactly until the index
    /// is rebuilt. The text is the error.
    Damaged(String),
}

/// An encrypted, single-file agent memory database.
pub struct Mnemo {
    /// 12.4: the lock layer's note for a handle opened through it for a
    /// long operation ([`Mnemo::open_exclusive`], compaction): its
    /// `lock-info` line, removed when the handle drops. Declared first so
    /// it drops before `pager`, whose file's unlock comes after it.
    lock_note: Option<crate::shared::Held>,
    /// 12.3: what this handle has to tell its owner once, such as a
    /// passphrase on raw-key KDF parameters ([`Mnemo::notices`]).
    notices: Vec<String>,
    pager: Pager,
    header: Header,
    catalog: Vec<CatalogEntry>,
    index: IdIndex,
    /// The path this handle opened, made absolute at open (so a later
    /// change of the process's directory doesn't change what it names).
    /// `ensure_not_replaced` checks that it still names the open file.
    path: PathBuf,
    dimensions: usize,
    kdf: KdfParams,
    /// Set whenever the catalog changes; drives whether `flush` rewrites it.
    dirty_catalog: bool,
    /// Optional IVF+PQ approximate-nearest-neighbour index.
    ann: Option<IvfPqIndex>,
    /// Set whenever the in-memory ANN index differs from the persisted one.
    /// PERF-1: `flush` persists it only per [`IndexPersist`]'s policy.
    dirty_index: bool,
    /// PERF-1: index persistence policy state.
    index_persist: IndexPersist,
    /// PERF-1 step 3: the header points at a persisted ANN index that
    /// hasn't been loaded yet. It loads on first use (`ensure_ann`).
    ann_unloaded: bool,
    /// RB-015.1 (v0.19.1): the persisted index run didn't load (a damaged
    /// page or a run that doesn't decode), so this handle recalls exactly.
    /// On a read-write handle, the next commit that writes rebuilds it.
    index_repair: bool,
    /// Append-only manifest of committed snapshots, oldest first. Capped
    /// at [`Mnemo::max_snapshots`] entries on every flush — the oldest
    /// entries are pruned first.
    manifest: Vec<Snapshot>,
    /// Maximum manifest entries to retain across flushes. `0` disables
    /// the cap (retain forever). Defaults to [`DEFAULT_MAX_SNAPSHOTS`].
    max_snapshots: usize,
    /// If `true`, this handle was opened via [`Mnemo::open_read_only`] and
    /// every mutating API returns [`MnemoError::ReadOnly`]. The underlying
    /// file was opened without write permission and holds an OS shared
    /// lock; the OS would reject a write() anyway, but gating in Rust
    /// gives callers a clean, typed error.
    read_only: bool,
    /// Result-cache directory (Phase 10.1). See [`crate::result_cache`].
    /// Loaded from `header.cache_start` on open; persisted on `flush`
    /// via the same seal_run pipeline as catalog/index/manifest.
    cache_dir: Vec<CacheDirectoryEntry>,
    /// In-memory index over `cache_dir` for O(1) `(namespace, key_hash)`
    /// lookups. Rebuilt on open + kept in sync on `cache_put`/`delete`.
    cache_idx: DirectoryIndex,
    /// Set whenever `cache_dir` changes; drives whether `flush` rewrites
    /// the cache directory run.
    dirty_cache: bool,
    /// Per-namespace eviction budgets. Missing entries fall back to
    /// [`CacheBudget::default`]. Not persisted (per-handle policy).
    cache_budgets: std::collections::HashMap<String, CacheBudget>,
    /// Flush policy for cache mutations. Memory writes ignore this and
    /// always behave as `Strict`.
    cache_flush_policy: CacheFlushPolicy,
    /// Bookkeeping for `CacheFlushPolicy::Batched` — pending mutation
    /// count and first-dirty timestamp.
    cache_batch: BatchState,
    /// In-memory hit/miss/eviction counters (reset on reopen).
    cache_counters: CounterState,
    /// Optional handle-scoped embedder (Phase 3, PR 10a). Registered
    /// via [`Mnemo::set_embedder`]; consulted by [`Mnemo::remember_text`]
    /// and [`RecallRequest::from_text`]. `None` means text-side APIs
    /// return [`MnemoError::Invalid`] with a "no embedder" message.
    /// Not persisted — the handle is re-registered after every open.
    embedder: Option<std::sync::Arc<dyn Embedder>>,
    /// Fsyncs issued by the most recent `flush()` call. Snapshotted
    /// from the thread-local fsync counter in `lib.rs::fsync_counter`:
    /// `flush()` reads it on entry, does its work (each `sync_all` the
    /// pager / wal / recovery path makes bumps the counter), and
    /// stores the delta here. `0` on a fresh handle before any flush,
    /// or on a read-only handle where `flush()` short-circuits.
    /// Exposed through [`Stats::fsyncs_last_flush`] for diagnostics —
    /// the Phase 6 planner wants this before deciding whether cutting
    /// fsync count is a viable write-latency win.
    fsyncs_last_flush: u32,
    /// FIX-1 R-001.8 part 2: lazy cache of the distinct agent IDs
    /// across every live memory, built once on first `stats()` call
    /// per handle. `remember()` adds to it in O(1); `delete()` can't
    /// cheaply tell whether the removed memory was the last of its
    /// agent (the agent lives in the encrypted body, not the catalog
    /// — pre-v9 format), so it just invalidates the set and the next
    /// `stats()` call rebuilds. Pre-FIX-1 every `stats()` call
    /// decrypted every live memory to collect agents, turning an
    /// otherwise-cheap diagnostic into an O(N) decrypt.
    agent_set: Option<std::collections::BTreeSet<String>>,
    /// Phase 12.1 lazy caches, built together on the first keyed op this
    /// handle sees (`remember_keyed`, `update` that touches `_mnemo.key`,
    /// or any `history(...)` call). Both are maintained incrementally
    /// after that. `None` → not built yet; `Some(…)` → authoritative.
    ///
    /// * `key_index`: `(scope_owner, key) → ULID bytes` of the **live**
    ///   record for each keyed slot. `scope_owner` is `Some(agent_id)`
    ///   for a `Private` scope slot and `None` for a `Shared` one, so a
    ///   private write never collides with a shared one.
    /// * `superseded`: the ULID bytes of every record that has been
    ///   superseded (`_mnemo.superseded_by` set on it). `recall` and
    ///   `about` skip these before any decrypt.
    ///
    /// Building both costs one scan over live records (~1s at 100K with
    /// hardware AES) and happens at most once per handle. A format bump
    /// to v9 moves the key into the catalog row so the scan goes away.
    key_index: Option<std::collections::HashMap<KeySlot, u128>>,
    superseded: Option<std::collections::HashSet<u128>>,
    /// R-004.2: thread layers + onboarding ids, built by the same lazy scan.
    layers: Option<LayerCache>,
    /// REKEY-1 (RB-004.2): what the last successful rekey couldn't scrub
    /// once the new secret was in force (see [`Mnemo::rekey_cleanup_error`]).
    rekey_cleanup: Option<String>,
    /// 12.4 shared mode: access statistics from reads made under the
    /// shared lock (recall hits, cache hits), applied with this handle's
    /// next commit. `None` on every other handle.
    access_delta: Option<shared::AccessDelta>,
    /// 12.4 shared mode: the transaction id of the commit `flush` had
    /// reached the WAL with, when it fails after that point. A shared write
    /// uses it to tell a lost write from one that may be in the file.
    commit_point: Option<u64>,
    /// v0.20.0 (v0200-1r): the transaction id of a commit that failed at or
    /// after its commit point. The handle can't tell whether it's in the
    /// file, and its header and free list describe the failed attempt, so
    /// every later `flush` refuses with [`MnemoError::MaybeStored`] until
    /// the file is reopened (the open finishes the commit or drops it).
    commit_failed: Option<u64>,
    /// 12.4 shared mode (RB-007.5): a `flush` since the window started
    /// committed. Set by every committing flush; a shared write window
    /// clears it first, and then knows that part of the window is in the
    /// file when a later step fails.
    window_committed: bool,
    /// 12.4 shared mode: this handle is a shared handle's state, so a
    /// `rekey` inside a window is refused (`SharedMnemo::rekey` does it and
    /// updates the kept secret).
    shared: bool,
    /// FMT-9e: thread turns are compressed once older than this many
    /// seconds (`0`: at write). Per handle, not persisted.
    turn_compress_after: i64,
    /// 13a: stamped as `_mnemo.author` on each new record this handle
    /// writes ([`Mnemo::set_author`]).
    author: Option<String>,
    /// 13a (13.3): this handle's process holds the author's presence lock
    /// (a shared handle's [`SharedMnemo::hold_presence`]), so its claims
    /// may lapse early when it dies.
    presence_held: bool,
    /// 13a: seconds added to the clock coordination reads (tests only, via
    /// a dev-hooks setter).
    clock_offset: i64,
    /// v0.21.0 (13.7): the largest `_mnemo.hlc` this handle has stamped or
    /// read; the next stamp goes past it.
    hlc_last: u64,
    /// v0.21.0 (13.7): the rest of the clock's state for this handle.
    hlc_clock: HlcClock,
    /// RB-013.1: the ids of coordination records whose v9 row an older
    /// build re-tagged as a fact (its `compact` rewrites every row), found
    /// once per handle by decrypting the `episodic` fact rows.
    legacy_coordination: Option<std::collections::HashSet<u128>>,
    /// FMT-9 (a): the committed free list (v9; always empty on v8). Pages
    /// allocated from it since the last commit are already removed.
    free: FreeList,
    /// FMT-9 (a): runs this transaction stopped referencing (overwritten
    /// or deleted records, tombstoned cache entries, a relocated WAL
    /// region). The next commit adds them to the free list, freed at its
    /// own transaction id.
    pending_free: Vec<(u64, u64)>,
    /// FMT-9 (a): the free list changed (an allocation took pages from it)
    /// and must be rewritten by the next commit.
    free_dirty: bool,
    /// FMT-9 (b): the key-slot run (v9; empty until Phase 13.2 adds slots).
    key_slots: KeySlotRun,
    /// FMT-9 (b): `key_slots` changed since the last commit.
    dirty_keys: bool,
    /// FMT-9: this writable session has burned a transaction id with a
    /// durable header-only commit (`ensure_gen_lease`), so the generations
    /// its pages carry can't repeat ones a crashed earlier session used.
    gen_leased: bool,
    /// FMT-9b: the fp16 vector column (v9; unused on v8).
    col: VecColumn,
    /// FMT-9b.2: packed record pages (v9; unused on v8).
    recs: RecPages,
    /// FMT-9d: the BM25 keyword index (v9; unused on v8).
    bm25: Bm25State,
    /// FMT-9d: test hook: write this layout byte instead of the current
    /// one (to exercise the unknown-layout path).
    index_layout_override: Option<u8>,
    /// FMT-9d: during one recall, each keyword match's normalised BM25
    /// score, by id.
    kw: Option<std::collections::HashMap<u128, f32>>,
    /// FMT-9c.2: catalog rows changed since the last commit (v9 writes
    /// them as a delta run instead of the whole catalog).
    dirty_rows: std::collections::BTreeSet<usize>,
    /// FMT-9c.2: the delta runs on top of the base catalog, oldest first,
    /// and how many rows they hold in all.
    delta_chain: Vec<RunPtr>,
    delta_rows: usize,
    /// FMT-9c.3: the ANN index's delta runs on top of its base run, oldest
    /// first, and how many changes they hold in all.
    index_chain: Vec<RunPtr>,
    index_chain_ops: usize,
    /// FMT-9c.3: the next commit writes the whole index (after a build,
    /// rebuild or restore).
    index_rebase: bool,
    /// FMT-9c.3: this flush's index changes, when it writes them as a
    /// delta run.
    index_delta_ops: Option<Vec<IndexOp>>,
    /// FMT-9c.2: the next commit writes a whole base catalog (after a
    /// restore, or when the chain has grown too long).
    catalog_rewrite: bool,
    /// Deleted catalog row IDs eliminated by merge without a live tombstone
    /// naming them (e.g. deduplicated tombstones or settled conflict copies);
    /// purged from the catalog base on the next flush so markerless-delete
    /// detection never mistakes them for pre-v0.21 deletes.
    purge_merged_ids: std::collections::HashSet<u128>,
    /// FMT-9c: the snapshot count was set explicitly (config or
    /// `set_max_snapshots`), which replaces v9's default retention policy.
    snapshot_cap_explicit: bool,
    /// v0.33.0: snapshot retention policy when `snapshot_cap_explicit` is false.
    snapshot_retention: SnapshotRetention,
    /// v0.33.0: whether newly ingested thread turns store embedding vectors
    /// (`false` = BM25-only vectorless turns; facts always keep exact fp16).
    embed_turns: bool,
    /// FMT-9b: keep the column resident while it fits this many bytes.
    vector_cache_budget: usize,
    /// v0.28.0 (`REV-036.2`): optional workspace/repository root for root-only
    /// `.mnemoignore` + symlink containment on write/ref paths. Per-handle,
    /// not persisted.
    workspace_root: Option<PathBuf>,
}

/// Composite key for the lazy `key_index` on `Mnemo`. A slot is identified
/// by `(scope_owner, key)`:
/// * `Scope::Private` writes carry the owning agent → `Some(agent_id)`.
/// * `Scope::Shared` writes are per-file → `None`.
///
/// A private write never supersedes a shared one, and the reverse is also
/// true. Scope lives on `Memory.scope`, agent on `Memory.agent_id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct KeySlot {
    /// `Some(agent_id)` for `Scope::Private`, `None` for `Scope::Shared`.
    pub(crate) scope_owner: Option<String>,
    /// The caller-supplied key string, exactly as given (no case-fold).
    pub(crate) key: String,
}

/// v0.21.0 (13.7): a handle's clock state beyond its largest stamp.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct HlcClock {
    /// Milliseconds added to the wall clock (tests only, through a
    /// dev-hooks setter or `MNEMO_DEV_HLC_OFFSET_MS`; RB-019.8).
    pub(super) offset_ms: i64,
    /// A wall clock held at this many unix ms (tests only), so two copies
    /// can stamp the same millisecond.
    pub(super) frozen_ms: Option<u64>,
    /// Write as a build before v0.21 did (tests only, RB-020.4): no stamp
    /// on a write, no tombstone for a delete.
    pub(super) older_build: bool,
    /// The first stamp this handle wrote, for the manifest's
    /// `_mnemo.hlc_since` (RB-019.1).
    pub(super) first: Option<u64>,
    /// The manifest was checked for `_mnemo.hlc_since` (and given it).
    pub(super) since_done: bool,
    /// The clock-ahead notice was given ([`HLC_AHEAD_NOTICE_MS`]).
    pub(super) ahead_noted: bool,
}

/// True if a memory's metadata marks it as the canonical onboarding manifest
/// (`metadata.topic == "manifest"`). Used by [`Mnemo::about`] to hoist the
/// manifest to the top of the briefing regardless of importance ordering.
fn is_manifest(m: &Memory) -> bool {
    m.metadata
        .get("topic")
        .and_then(|v| v.as_str())
        .map(|s| s.eq_ignore_ascii_case("manifest"))
        .unwrap_or(false)
}

/// PERF-1 step 4: ULID → catalog row, as an open-addressing table of `u32`
/// row numbers: 4 bytes a slot, about 5 bytes an entry, against about 43
/// for the `HashMap<u128, usize>` it replaces. A probe compares against the
/// catalog's own id at that row, so the ids aren't stored twice. Rows are
/// never removed (a delete only tombstones the catalog entry), so there's
/// no delete path.
#[derive(Debug, Clone, Default)]
struct IdIndex {
    slots: Vec<u32>,
    len: usize,
}

const NO_ROW: u32 = u32::MAX;

impl IdIndex {
    fn build(catalog: &[CatalogEntry]) -> IdIndex {
        let mut t = IdIndex {
            slots: vec![NO_ROW; crate::index::table_capacity_for(catalog.len())],
            len: 0,
        };
        for (row, e) in catalog.iter().enumerate() {
            t.insert(e.id, row, catalog);
        }
        t
    }

    /// The catalog row holding `id`, if any.
    fn get(&self, id: u128, catalog: &[CatalogEntry]) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let cap = self.slots.len();
        let mut i = crate::index::slot_home(id, cap);
        loop {
            let row = self.slots[i];
            if row == NO_ROW {
                return None;
            }
            if catalog[row as usize].id == id {
                return Some(row as usize);
            }
            i = crate::index::next_slot(i, cap);
        }
    }

    /// Map `id` to `row`. `catalog` must hold every row already in the
    /// table (the new row may not be pushed yet).
    fn insert(&mut self, id: u128, row: usize, catalog: &[CatalogEntry]) {
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            let cap = (self.slots.len() * 2).max(crate::index::table_capacity_for(self.len + 1));
            let old = std::mem::replace(&mut self.slots, vec![NO_ROW; cap]);
            self.len = 0;
            for r in old.into_iter().filter(|&r| r != NO_ROW) {
                self.insert(catalog[r as usize].id, r as usize, catalog);
            }
        }
        let cap = self.slots.len();
        let mut i = crate::index::slot_home(id, cap);
        loop {
            let r = self.slots[i];
            if r == NO_ROW {
                self.slots[i] = row as u32;
                self.len += 1;
                return;
            }
            if catalog[r as usize].id == id {
                self.slots[i] = row as u32;
                return;
            }
            i = crate::index::next_slot(i, cap);
        }
    }

    #[cfg(feature = "dev-hooks")]
    fn heap_bytes(&self) -> usize {
        self.slots.capacity() * std::mem::size_of::<u32>()
    }
}

/// Build the ULID → catalog-row lookup.
fn build_id_index(catalog: &[CatalogEntry]) -> IdIndex {
    IdIndex::build(catalog)
}

// ---------------------------------------------------------------------------
// Phase 12.7a helpers used by `ingest_thread`.
// ---------------------------------------------------------------------------

/// PERF-1 / FMT-9: was this catalog row written after the persisted index
/// run? v8 allocates pages monotonically, so a record past the run's first
/// page is newer. v9 reuses pages, so it compares generations instead.
fn written_after_index(e: &CatalogEntry, v9: bool, index_start: u64, index_gen: u64) -> bool {
    if v9 {
        // `start_page` 0: packed at the next flush, so certainly newer.
        e.start_page == 0 || e.gen > index_gen
    } else {
        e.start_page > index_start
    }
}

/// Whether a record belongs in the ANN index: facts only. Thread-archive
/// turns, essence items and thread links are read by kind and scope, never
/// by similarity, so they stay out (R-004.2).
/// v0.16.1: a thread turn whose content is only transcript markers
/// ([`MNEMO_META_MARKERS_ONLY`]), by its flag or, for one saved before the
/// flag, by its content.
pub(super) fn is_markers_only_turn(m: &Memory) -> bool {
    meta_str(m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_TURN)
        && (m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
            || crate::transcript::is_marker_only(&m.content))
}

#[cfg(test)]
#[test]
fn a_marker_only_turn_saved_before_the_flag_is_recognised_by_its_content() {
    let turn = |content: &str| {
        let mut m = Memory::new(content, MemoryType::Episodic, vec![1.0]);
        m.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_TURN.into()),
        );
        m
    };
    assert!(is_markers_only_turn(&turn("[thinking]")));
    assert!(is_markers_only_turn(&turn(
        "[tool_use name=mcp__mnemo__remember]"
    )));
    assert!(!is_markers_only_turn(&turn(
        "staging-7\n[tool_use name=Bash]"
    )));
    // Only turns: a fact that reads like a marker is a fact.
    assert!(!is_markers_only_turn(&Memory::new(
        "[thinking]",
        MemoryType::Semantic,
        vec![1.0]
    )));
}

/// 13a: a caller's `_mnemo.*` keys: [`crate::memory::CALLER_KEYS`] are
/// allowed and checked; any other is refused.
pub(super) fn check_caller_reserved(metadata: &Map<String, Value>) -> Result<()> {
    for (k, v) in metadata {
        if !k.starts_with(crate::memory::MNEMO_META_NS) {
            continue;
        }
        if !is_caller_key(k) {
            return Err(crud::reserved_key_error(k));
        }
        crate::memory::check_caller_key(k, v).map_err(MnemoError::Invalid)?;
    }
    Ok(())
}

fn is_ann_kind(m: &Memory) -> bool {
    !matches!(
        m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str()),
        Some(MNEMO_META_KIND_TURN)
            | Some(MNEMO_META_KIND_ESSENCE)
            | Some(MNEMO_META_KIND_THREAD_LINK)
            | Some(MNEMO_META_KIND_COMMIT_EVENT)
            | Some(crate::policy::MNEMO_META_KIND_POLICY)
            | Some(links::MNEMO_META_KIND_CANONICAL_LINK)
    ) && !is_coordination(m)
}
