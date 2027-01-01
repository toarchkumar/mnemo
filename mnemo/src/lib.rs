//! # Mnemo
//!
//! Mnemo is an **encrypted, single-file, portable agent-memory engine**.
//!
//! A whole memory store — vectors, content, metadata, and the multi-signal
//! recall machinery an agent needs — lives in one file you can copy, back up,
//! or hand to another process. The file is encrypted at rest with a two-tier
//! key hierarchy: an Argon2id key-encryption key (KEK) derived from a
//! passphrase wraps a random data-encryption key (DEK), and the DEK encrypts
//! every page with AES-256-GCM.
//!
//! ## Quick start
//!
//! ```no_run
//! use mnemo_engine::{Mnemo, MnemoConfig, Memory, MemoryType, RecallRequest};
//!
//! # fn main() -> mnemo_engine::Result<()> {
//! let cfg = MnemoConfig { dimensions: 3, ..Default::default() };
//! let mut db = Mnemo::create("agent.mnemo", "correct horse battery", cfg)?;
//!
//! db.remember(
//!     Memory::new("the user prefers dark mode", MemoryType::Semantic, vec![0.1, 0.2, 0.9])
//!         .with_agent("assistant-1")
//!         .with_importance(0.8),
//! )?;
//! db.flush()?;
//!
//! let hits = db.recall(&RecallRequest::new(vec![0.1, 0.2, 0.9]).top_k(5))?;
//! for h in hits {
//!     println!("{:.3}  {}", h.score, h.memory.content);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## What is and is not built
//!
//! This crate implements a real, tested core: the encrypted single-file
//! storage engine, the crypto layer, the agent-memory model, multi-signal
//! recall, an IVF+PQ approximate-nearest-neighbour index, a write-ahead log,
//! snapshot-based point-in-time recovery, a bounded LRU page cache, and the
//! [`Session`] conversation wrapper. Exact brute-force search remains
//! available as the ground-truth baseline; a built index makes
//! [`Mnemo::recall`] sub-linear. Each [`Mnemo::flush`] is one atomic,
//! WAL-committed transaction and a restorable snapshot — [`Mnemo::restore_to`]
//! rewinds the database to any past transaction. Python and TypeScript
//! language bindings are the one documented roadmap item — see the README.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// v0.20.2: the MCP `tools/list` schema is one `json!` literal, and the
// `get` tool took it past the macro's default depth of 128.
#![recursion_limit = "256"]
// Since step 5a (MSRV 1.92, now 1.94): `as_chunks` (stable since 1.88) is within the
// MSRV, so clippy suggests it for every constant-size `chunks_exact`. Those
// are the hot kernels (PQ distance tables, fp16 vectors, the WAL checksum);
// rewriting them waits for a change that measures them with the benches.
// `unknown_lints` first, so a clippy older than the lint (before 1.100)
// doesn't fail on its name.
#![allow(unknown_lints)]
#![allow(clippy::chunks_exact_to_as_chunks)]

/// v0.21.2 (REV-023.1): single-call budgeted persona cold-start packet (`boot`).
pub mod boot;
/// v0.25.0 (`REV-016.1`, `REV-029.2`): session-side multi-brain federation (`BrainSet`).
pub mod brain_set;
/// 12.3 step 5 (v0.15): the built-in embedder (snowflake-arctic-embed-xs on
/// candle), behind the `embed-candle` feature.
#[cfg(feature = "embed-candle")]
pub mod builtin;
mod cache;
mod commit_json;
mod crypto;
mod embed;
mod embed_cmd;
mod error;
mod format;
mod freelist;
pub mod guide;
mod ident;
mod index;
pub mod keys;
mod keyslot;
pub mod mcp;
mod memory;
mod pager;
/// v0.28.0 (`spec.v0280` rev 2, `REV-034.2`, `REV-036.2`): inside-brain privacy
/// policy, precision-first PII/secret enforcement, `.mnemoignore`, and
/// `protect.read_only` path matching.
pub mod policy;
/// v0.26.0 (`spec.v0260` rev 2, `REV-031.3`): epistemic provenance core & confirmation.
pub mod provenance;
pub mod redact;
/// v0.28.0 (`spec.v0280` rev 2, `REV-034.4`, `REV-036.3`): template-free
/// deterministic Markdown/CSV projection with OWASP formula neutralization.
pub mod render;
mod result_cache;
mod session;
mod shared;
mod store;
/// v0.22.0 step 1 (`REV-020.1`, `RB-021.4`, `RB-021.6`): zero-dependency pure
/// merge/replay transition core and production SHA-256 projection.
pub mod sync;
mod text;
mod transcript;
mod veccol;
mod wal;
pub mod workspaces;

pub use brain_set::{
    check_auto_discovered_path, validate_alias, AttachMode, AttachSpec, AttachedBrain,
    AttachedStatus, BrainRecallStatus, BrainSet, FederatedHit, FederatedRecallRequest,
    FederatedRecallResult, ATTACHED_SCORE_MULTIPLIER, PRIMARY_ALIAS, PRIMARY_BUDGET_FLOOR_PCT,
};
#[cfg(feature = "embed-candle")]
pub use builtin::BuiltinEmbedder;
pub use commit_json::{parse_commit_batch_json, parse_timestamp_or_date, parse_ttl_value};
pub use crypto::{KdfParams, SecretKind};
pub use embed::{Embedder, EmbedderIdentity};
pub use embed_cmd::{EmbedCmd, DEFAULT_EMBED_TIMEOUT};
pub use error::{MnemoError, Result};
pub use index::{IndexConfig, IndexInfo};
/// 13a: the coordination kinds and the reserved keys a caller may set.
pub use memory::{
    check_caller_key, is_caller_key, is_coordination, valid_agent_id, CALLER_KEYS,
    CONFIRMED_VIA_VALUES, COORDINATION_KINDS, EPISTEMIC_VALUES, MNEMO_META_AS_OF,
    MNEMO_META_AUTHOR, MNEMO_META_COMMIT_MESSAGE, MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY,
    MNEMO_META_CONFIRMED_VIA, MNEMO_META_DEFAULT_AGENT, MNEMO_META_EPISTEMIC,
    MNEMO_META_EVENT_DIGEST, MNEMO_META_EVENT_ID, MNEMO_META_KIND_CLAIM,
    MNEMO_META_KIND_COMMIT_EVENT, MNEMO_META_KIND_MESSAGE, MNEMO_META_KIND_PRESENCE,
    MNEMO_META_KIND_TASK, MNEMO_META_PINNED, MNEMO_META_PIN_SCOPE, MNEMO_META_REVIEW_BY,
    MNEMO_META_VISIBILITY, VISIBILITY_LEVELS,
};
/// 13a (13.5, 13.6): visibility and freshness.
pub use memory::{
    date_of, is_merge_conflict, local_repo_file_ref, parse_duration_secs, stale_after, stale_since,
    visibility_of, VisibilitySet,
};
/// 13a (13.1): messages between agents.
pub use memory::{
    delivery, MESSAGE_ACKED, MESSAGE_ACKED_KEEP_SECS, MESSAGE_BODY_MAX, MESSAGE_PAIR_CARRY_SECS,
    MESSAGE_SUBJECT_MAX, MESSAGE_UNREAD, MNEMO_META_ACKED_AT, MNEMO_META_CONVERSATION,
    MNEMO_META_DELIVERY, MNEMO_META_FROM, MNEMO_META_HOPS, MNEMO_META_TO,
};
/// v0.18.0 (13a step 8b): review findings.
pub use memory::{
    finding_status, FINDING_BODY_MAX, FINDING_CATEGORIES, FINDING_PRIORITIES, FINDING_TITLE_MAX,
    MNEMO_META_BATCH, MNEMO_META_CATEGORY, MNEMO_META_FINDING_ID, MNEMO_META_KIND_FINDING,
    MNEMO_META_PRIORITY, MNEMO_META_TRIAGE, MNEMO_META_TRIAGED_BY, MNEMO_META_VERIFIED_BY,
    MNEMO_META_VERIFIED_REF,
};
pub use memory::{
    status as essence_status, CommitBatch, CommitFactOutcome, CommitReport, EssenceOp,
    EssenceOpKind, EssenceScope, EssenceSection, ExportedTurn, Filter, FilterTerm, IngestReport,
    KeyScope, KeyedMemory, Memory, MemoryPatch, MemoryType, Metric, Scope, ScoreWeights,
    ThreadTurn, TurnPolicy, WriteOutcome, CONTINUATION_TIMELINE_ENTRIES,
    ESSENCE_DEFAULT_RENDER_BYTES, ESSENCE_SECTION_MAX_BYTES, ESSENCE_TIMELINE_MAX_BYTES,
    ESSENCE_TRANSITIONS, FINDING_TRANSITIONS, MNEMO_META_CONTINUES, MNEMO_META_FOLDED_TURN_IDS,
    MNEMO_META_INVALID_AT, MNEMO_META_KEY, MNEMO_META_KIND, MNEMO_META_KIND_ESSENCE,
    MNEMO_META_KIND_THREAD_LINK, MNEMO_META_KIND_TURN, MNEMO_META_LENGTH, MNEMO_META_LINKS,
    MNEMO_META_MARKERS_ONLY, MNEMO_META_NS, MNEMO_META_PART, MNEMO_META_REFS, MNEMO_META_ROLE,
    MNEMO_META_SECTION, MNEMO_META_SEQ, MNEMO_META_SHA256, MNEMO_META_SOURCE_THREAD,
    MNEMO_META_SOURCE_TURNS, MNEMO_META_STATUS, MNEMO_META_STATUS_HISTORY,
    MNEMO_META_SUPERSEDED_BY, MNEMO_META_SUPERSEDES, MNEMO_META_THREAD, MNEMO_META_TURN_ID,
    MNEMO_META_UPDATED_AT, TASK_TRANSITIONS, THREAD_TOOL_RESULT_TRUNCATE_BYTES,
    THREAD_TURN_CHUNK_BYTES,
};
/// 13a (13.1): tasks.
pub use memory::{
    task_status, MNEMO_META_AFTER, MNEMO_META_CREATOR, MNEMO_META_OWNER, MNEMO_META_PRE_APPROVED,
    MNEMO_META_SLUG, TASK_CLAIM_TTL, TASK_CLAIM_WARN_SECS, TASK_DONE_EXPORT_KEEP_SECS,
    TASK_SLUG_MAX,
};
/// 13a (13.3): claims and presence.
pub use memory::{
    CLAIM_LAPSE_GRACE_SECS, CLAIM_TOPIC_MAX, CLAIM_TTL_DEFAULT, CLAIM_TTL_MAX, CLAIM_TTL_MIN,
    PRESENCE_EVERY_SECS,
};
/// v0.21.0 (13.7): the clock stamp and the tombstone's keys.
pub use memory::{
    HLC_AHEAD_NOTICE_MS, HLC_PREV_KEEP, MNEMO_META_DELETED_AT, MNEMO_META_FIRST_HLC,
    MNEMO_META_HLC, MNEMO_META_HLC_PREV, MNEMO_META_HLC_SINCE, MNEMO_META_KIND_TOMBSTONE,
    MNEMO_META_MERGE_CONFLICT, MNEMO_META_MERGE_HEADS, MNEMO_META_MERGE_LINKED,
    MNEMO_META_MERGE_NAME, MNEMO_META_MERGE_SETTLED, MNEMO_META_MERGE_SOURCE,
    MNEMO_META_MERGE_STATUS_CONFLICT, MNEMO_META_MERGE_STATUS_HEADS, MNEMO_META_TOMBSTONE_AFTER,
    MNEMO_META_TOMBSTONE_KEY, MNEMO_META_TOMBSTONE_OF, MNEMO_META_TOMBSTONE_OWNER,
    MNEMO_META_TOMBSTONE_SUPERSEDES, MNEMO_META_TOMBSTONE_THREAD, MNEMO_META_TOMBSTONE_TURN,
    MNEMO_META_VER,
};
/// 13a (13.1b): the wake-up guardrails.
pub use memory::{
    HOP_CAP, MNEMO_META_CREATOR_WAKE_LEN, MNEMO_META_WAKE_PAUSED, PAIR_BURST, PAIR_BURST_SECS,
    WAKE_COOLDOWN_SECS, WAKE_PER_HOUR,
};
pub use policy::{
    check_brain_no_symlink, detect_workspace_root_from_cwd, detect_workspace_root_from_dir,
    find_in_workspace_dot_brain, find_migrated_git_workspace_brain, find_non_git_workspace_brain,
    glob_match, is_home_or_root, is_reserved_policy_key, path_is_ignored, path_is_protected,
    resolve_candidate_paths, resolve_git_workspace_brain, MnemoIgnore, PolicyMode, PolicyPreset,
    PolicyTextOutcome, PrivacyPolicy, MNEMO_META_KIND_POLICY, POLICY_KEY_PREFIX, POLICY_MAX_GLOBS,
    POLICY_MAX_PATTERNS, POLICY_MAX_PATTERN_BYTES, POLICY_PRIVACY_KEY, WORKSPACE_BRAIN_DIR,
    WORKSPACE_BRAIN_DIR_NOSYNC, WORKSPACE_BRAIN_FILE,
};
pub use provenance::{
    classify_memory, confirmed_empty_hint, extract_sources, is_confirmed_active, normalize_ref,
    parse_between, parse_commit_trailers, parse_date_ymd, ref_matches_file, ref_matches_prefix,
    ref_matches_target, BriefOptions, BriefReport, ConfirmOpts, ConsolidationActivity,
    EpistemicState, WhyEntry, WhyOpenQuestion, WhyOptions, WhyRelatedFinding, WhyRelatedTask,
    WhyReport, DEFAULT_BRIEF_BUDGET_BYTES, DEFAULT_WHY_BUDGET_BYTES, WHY_CONFIDENCE_THRESHOLD,
};
pub use render::{
    csv_escape_cell, markdown_escape_cell, render as render_memories, render_wiki, RenderColumn,
    RenderFilter, RenderFormat, RenderOptions, RenderResult, WikiCounts, WikiRenderResult,
    WIKI_FILENAMES,
};
pub use result_cache::{
    CacheBudget, CacheFlushPolicy, CachePutOpts, CacheStats, CachedValue, SemanticCachePutOpts,
    DEFAULT_BATCH_MAX_AGE, DEFAULT_BATCH_MAX_DIRTY, DEFAULT_MAX_BYTES, DEFAULT_MAX_ENTRIES,
    DEFAULT_SEMANTIC_THRESHOLD,
};
pub use session::{Role, Session, Turn};
pub use shared::{sidecar_notes, try_acquire_move_lock, CancelToken, MoveLockGuard, SharedOptions};
pub use store::brief_from_export;
pub use store::policy::extract_ref_path_for_policy;
#[doc(hidden)]
#[cfg(feature = "dev-hooks")]
pub use store::BudgetReport;
pub use store::{
    calibrate_bm25_fallback, slug_of, AgentSnapshot, Alive, Claim, ClaimOutcome, ClaimStatus,
    CoordinationSnapshot, FindingsSnapshot, InboxSnapshot, KindCounts, Message, MessageSummary,
    MilestoneSummary, NewWork, Presence, SnapshotBrainStats, SnapshotSyncSummary, Stale, Task,
    TaskClaim, TaskLost, TaskOutcome, TaskSpec, TaskStatusCounts, TaskSummary, TaskTaken,
    TasksSnapshot, WaiterInfo, Wake, WakeItems, WakePauseInfo, FEDERATED_BM25_CAP,
    FEDERATED_BM25_K, UNKEYED_STALE_SECS,
};
/// v0.18.0 (13a step 8b): review findings.
pub use store::{valid_finding_id, Finding, FindingFilter, FindingSpec};
/// v0.21.1 (G13): `mnemo backup`.
pub use store::{BackupOptions, BackupReport};
/// v0.28.0 (`REV-034.3`, `REV-036.3`): zero-omission pinned invariants &
/// canonical external file links.
pub use store::{
    CanonicalLinkCheck, CanonicalLinkRecord, CanonicalLinkStatState, CanonicalLinkStatus,
    CanonicalLinkVerifyState, PinnedItem, PinnedReport, PinnedScopeSummary,
    CANONICAL_HASH_MAX_BYTES, DEFAULT_PINNED_BUDGET, MNEMO_META_KIND_CANONICAL_LINK,
    PINNED_ISSUE_BYTES, PINNED_WARN_BYTES,
};
pub use store::{
    CloseError, CompactOptions, CompactReport, IndexCheck, Mnemo, MnemoConfig, RecallMode,
    RecallRequest, RecallResponse, RecallResult, ReembedReport, SharedMnemo, SnapshotInfo,
    SnapshotRetention, Stats, StatsSummary, VerifyReport, DEFAULT_KEYWORD_WEIGHT,
    DEFAULT_TEXT_KEYWORD_WEIGHT, DEFAULT_TURN_COMPRESS_AFTER_SECS, DEFAULT_VECTOR_CACHE_BUDGET,
    INDEX_PERSIST_EVERY_CHANGES, INDEX_PERSIST_EVERY_COMMITS, V9_ANN_MIN_FACTS, V9_RERANK_PER_HIT,
};
/// v0.24.0 (`REV-021.4`, `REV-027.1`, `REV-012.1`, `REV-018.2`): L1/L2 thread
/// foraging, zero-API-key 4-phase consolidation prep, and privacy-safe
/// snapshot diffing.
pub use store::{
    ConsolidateGather, ConsolidateOptions, ConsolidateOrient, ConsolidatePacket,
    ConsolidateStaleItem, ConsolidateThreadCandidate, DoctorCheck, DoctorOptions, DoctorReport,
    DoctorStatus, SnapshotDiff, SnapshotDiffEntry, SnapshotDiffKind, ThreadReadResult,
    ThreadReadTurn, ThreadSearchHit, ThreadSearchRequest, ThreadSummary, TurnContextSnippet,
    DEFAULT_CONSOLIDATE_BUDGET_BYTES, MAX_THREAD_SEARCH_CONTEXT_TURNS,
    THREAD_CONTEXT_SNIPPET_MAX_BYTES,
};
/// v0.24.0 (`REV-027.3`): safe near-duplicate fact detection & merge.
pub use store::{
    DedupeApplyReport, DedupeOptions, DuplicatePair, DEFAULT_DEDUPE_COSINE_THRESHOLD,
    DEFAULT_DEDUPE_JACCARD_THRESHOLD,
};
/// v0.22.0 step 2–3: encrypted sync lifecycle, state info, chunked export,
/// incremental in-place import, folder sync, and status.
pub use store::{
    ExportedEnvelopeInfo, SequenceGap, SyncCloneOptions, SyncCloneReport, SyncExportOptions,
    SyncExportReport, SyncFolderOptions, SyncFolderReport, SyncImportOptions, SyncImportReport,
    SyncInitOptions, SyncInitReport, SyncKeptKey, SyncNewReplicaOptions, SyncReplicaReport,
    SyncSince, SyncStatusReport,
};
/// v0.21.0 (13.7): `mnemo merge`.
pub use store::{
    MergeKeptKey, MergeOptions, MergeRename, MergeReport, MergeSecret, MergeSide,
    MERGE_LEAD_WARN_MS,
};
pub use sync::envelope::{
    open_envelope_bytes, peek_envelope_header, read_envelope_bounded, seal_envelope,
    EnvelopeEmbedder, EnvelopeHeader, EnvelopePayload, EnvelopeRecord, OpenedEnvelope,
    SealedEnvelope, ENVELOPE_FLAGS_V1, ENVELOPE_HEADER_LEN, ENVELOPE_MAGIC, ENVELOPE_MAX_BYTES,
    ENVELOPE_MAX_DECOMPRESSED_BYTES, ENVELOPE_MIN_BYTES, ENVELOPE_PAYLOAD_SCHEMA_VERSION,
    ENVELOPE_TARGET_UNCOMPRESSED_BYTES, ENVELOPE_VERSION,
};
pub use sync::folder::{ConflictCopyWarning, FolderScan, PendingFileNotice, ScannedEnvelope};
pub use sync::state::{
    PeerMeta, SyncOriginStatus, SyncStateInfo, INITIAL_KEY_EPOCH, SYNC_STATE_SCHEMA_VERSION,
};
pub use text::{KeywordIndex, KeywordTokenizer};
pub use transcript::{
    is_harness_only_turn, read_transcript, read_transcript_with, ToolResults, TranscriptFormat,
    TranscriptOptions, FOLDED_MARKER_SUMMARY_MAX_BYTES,
};

/// Re-export of [`ulid::Ulid`], the identifier type used for memories.
pub use ulid::Ulid;

// --- Fsync counter -----------------------------------------------------
//
// Instrumentation plumbing for the Phase 6 top-3 cost #2 fix: the
// planner wants to know how many `sync_all` calls each `flush()` issues
// before deciding whether to batch any of them. Every fsync call site
// bumps a thread-local counter; `Mnemo::flush` snapshots it before and
// after, exposing the delta on `Stats::fsyncs_last_flush`. Thread-local
// so handles on separate threads don't poison each other's counts; the
// engine's one-writer-at-a-time locking means a single handle sees a
// coherent stream.

mod fsync_counter {
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<u64> = const { Cell::new(0) };
    }

    /// Call once per `sync_all`.
    pub(crate) fn bump() {
        COUNT.with(|c| c.set(c.get().wrapping_add(1)));
        crate::pager::__io_trace(crate::pager::IoEvent::Sync);
    }

    /// Monotonic counter snapshot for this thread.
    pub(crate) fn count() -> u64 {
        COUNT.with(|c| c.get())
    }
}

pub(crate) use fsync_counter::{bump as bump_fsync, count as fsync_count};

/// Build-time cryptographic backend information.
///
/// Populated at compile time from the active `cfg` flags. On ARMv8
/// builds compiled with `--cfg aes_armv8 --cfg polyval_armv8` (set by
/// the repo's `.cargo/config.toml` and both CI workflows) the `aes`
/// and `polyval` crates emit hardware AES + PMULL instructions; without
/// those flags they fall back to a constant-time software path that
/// runs at roughly 5× the cost per page.
///
/// Published through [`build_info`], exposed by `mnemo info` on the
/// CLI and `mnemo.build_info()` from the Python binding. The point is
/// verification — nobody should have to profile a release build to find
/// out whether it's running software AES.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInfo {
    /// Package version (`CARGO_PKG_VERSION`), e.g. `"0.5.1"`.
    pub version: &'static str,
    /// Target triple this binary was built for, e.g.
    /// `"aarch64-apple-darwin"`.
    pub target: &'static str,
    /// Human-readable AES backend. One of:
    /// - `"armv8 hardware"` — ARM with `cfg(aes_armv8)`
    /// - `"armv8 software"` — ARM without the cfg; constant-time fallback
    /// - `"x86_64 AES-NI (runtime detect)"` — x86_64 with runtime
    ///   AES-NI detection in the `aes` crate
    /// - `"portable software"` — any other target
    pub aes_backend: &'static str,
    /// Human-readable PMULL/CLMUL backend used by GHASH (part of AES-GCM).
    /// Same shape as `aes_backend` but for `polyval`.
    pub polyval_backend: &'static str,
}

/// Report this build's cryptographic backend configuration.
///
/// Cheap — all fields are `&'static str` populated at compile time.
/// Safe to call from a hot path if, for some reason, that's useful.
pub fn build_info() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        target: TARGET_TRIPLE,
        aes_backend: aes_backend_name(),
        polyval_backend: polyval_backend_name(),
    }
}

/// Target triple baked in via the `TARGET` env var that `cargo` sets
/// for the host compile. Falls back to `"unknown"` if the var isn't
/// set at build time (shouldn't happen under cargo, but a build.rs-free
/// implementation keeps this crate build-script-free, so we use a
/// cfg-based dispatch as the second-best).
const TARGET_TRIPLE: &str = {
    // `env!("TARGET")` isn't set by cargo for crates; it's set by rustc
    // only for `std` builds. We approximate from `target_arch` /
    // `target_os` cfgs so this stays build-script-free. Good enough
    // for an info line; precise triples are a `cargo` or build.rs job.
    if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        "aarch64-apple-darwin"
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        "aarch64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "x86_64", target_os = "macos")) {
        "x86_64-apple-darwin"
    } else if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        "x86_64-unknown-linux-gnu"
    } else if cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        "x86_64-pc-windows-msvc"
    } else {
        "unknown"
    }
};

const fn aes_backend_name() -> &'static str {
    if cfg!(aes_armv8) {
        "armv8 hardware"
    } else if cfg!(target_arch = "aarch64") {
        // Software fallback is the dangerous case this whole mechanism
        // exists to surface — flag it clearly so `mnemo info` makes it
        // easy to notice a build picked up the slow path by mistake.
        "armv8 software (constant-time fallback)"
    } else if cfg!(target_arch = "x86_64") {
        // `aes` 0.8.4 on x86_64 picks AES-NI vs the software path at
        // runtime via the `cpufeatures` crate, so we can't tell from
        // cfg alone which path a given invocation takes. In practice
        // every x86_64 CPU shipped since ~2010 has AES-NI.
        "x86_64 AES-NI (runtime detect)"
    } else {
        "portable software"
    }
}

const fn polyval_backend_name() -> &'static str {
    if cfg!(polyval_armv8) {
        "armv8 PMULL hardware"
    } else if cfg!(target_arch = "aarch64") {
        "armv8 software (constant-time fallback)"
    } else if cfg!(target_arch = "x86_64") {
        "x86_64 CLMUL (runtime detect)"
    } else {
        "portable software"
    }
}

/// **Not a stable API** (`dev-hooks` builds only): how many `sync_all`
/// calls this thread has made, for step 5's bench to count a write's
/// fsyncs.
#[cfg(feature = "dev-hooks")]
#[doc(hidden)]
pub fn __fsync_count() -> u64 {
    fsync_count()
}

/// Test-only crash-injection surface used by the Phase 1.3 proptest
/// (`mnemo/tests/proptest_store.rs`). Compiled in under `cfg(test)`
/// and the `failpoints` feature only; absent from release builds.
///
/// **Not part of the stable public API.** The double-underscore
/// convention makes the "internal" contract obvious at the call site.
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub mod __failpoints {
    /// Arm the pager and WAL commit path to fail on the Nth
    /// subsequent write. `n = 0` fails the very next write; `n = -1`
    /// (or any negative) disables. One-shot — disarms on trigger.
    ///
    /// Every write is checked before the byte hits the file, so a
    /// triggered failure is guaranteed torn-BEFORE, never
    /// torn-AFTER — critical for the "either pre-flush or post-flush"
    /// invariant the property test asserts.
    pub fn set_writes_until_fail(n: i64) {
        crate::pager::failpoints::set_writes_until_fail(n)
    }

    /// Like [`set_writes_until_fail`], but `count` writes in a row fail.
    pub fn set_writes_until_fail_n(n: i64, count: u32) {
        crate::pager::failpoints::set_writes_until_fail_n(n, count)
    }

    /// Fail exactly the writes numbered in `ns` (from 0, counting from this
    /// call), consecutive or not; an empty set disarms it.
    pub fn set_writes_failing(ns: &[u64]) {
        crate::pager::failpoints::set_writes_failing(ns)
    }

    /// How many writes this thread has made since the last
    /// [`set_writes_failing`].
    pub fn writes_seen() -> u64 {
        crate::pager::failpoints::writes_seen()
    }

    /// v0.20.0 (PERF-2 3f): the Nth `sync_all` from now (`0` is the
    /// next) fails without syncing, once; `-1` disarms it. Per thread.
    pub fn set_syncs_until_fail(n: i64) {
        crate::pager::failpoints::set_syncs_until_fail(n)
    }

    /// v0.20.0 (PERF-2 3f): start (`true`, emptying it) or stop recording
    /// this thread's page writes, WAL commits and syncs; read them with
    /// [`io_trace`]. Per thread.
    pub fn set_io_trace(on: bool) {
        crate::pager::failpoints::set_io_trace(on)
    }

    /// The events recorded since [`set_io_trace`]`(true)`.
    pub fn io_trace() -> Vec<IoEvent> {
        crate::pager::failpoints::io_trace()
    }

    pub use crate::pager::failpoints::IoEvent;

    /// v0.19.1: make the next `count` reads that cover page `page` fail
    /// with an I/O error, in any thread; `count = 0` disarms it. It's
    /// process-wide, so a test that arms it runs in a binary of its own.
    pub fn set_page_read_fails(page: u64, count: u32) {
        crate::pager::failpoints::set_page_read_fails(page, count)
    }

    thread_local! {
        static AFTER_SHARED_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
        static BEFORE_SHARED_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Run `f` once, inside this thread's next shared-mode write, after the
    /// window's closure and before the window's commit (so after the
    /// window's identity check, 12.4 protocol step 4). Lets a test rename a
    /// file over the path the way an older build's compaction can.
    pub fn before_next_shared_commit(f: impl FnOnce() + 'static) {
        BEFORE_SHARED_COMMIT.with(|c| *c.borrow_mut() = Some(Box::new(f)));
    }

    pub(crate) fn run_before_shared_commit() {
        if let Some(f) = BEFORE_SHARED_COMMIT.with(|c| c.borrow_mut().take()) {
            f();
        }
    }

    /// Run `f` once, inside this thread's next shared-mode write, after its
    /// commit and before the identity check that follows (12.4 protocol
    /// step 8). Lets a test rename a file over the path at that moment.
    pub fn after_next_shared_commit(f: impl FnOnce() + 'static) {
        AFTER_SHARED_COMMIT.with(|c| *c.borrow_mut() = Some(Box::new(f)));
    }

    pub(crate) fn run_after_shared_commit() {
        if let Some(f) = AFTER_SHARED_COMMIT.with(|c| c.borrow_mut().take()) {
            f();
        }
    }

    thread_local! {
        static NEXT_TEMP_NAME: std::cell::RefCell<Option<std::path::PathBuf>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Make the next temp file name this thread asks for (compaction,
    /// `export_encrypted`, `export_rekeyed`) be `path`, once; the attempts
    /// after it are generated as usual. Lets a test plant a file or a
    /// symlink at the exact name the engine is about to use.
    pub fn set_next_temp_name(path: impl Into<std::path::PathBuf>) {
        NEXT_TEMP_NAME.with(|n| *n.borrow_mut() = Some(path.into()));
    }

    pub(crate) fn take_next_temp_name() -> Option<std::path::PathBuf> {
        NEXT_TEMP_NAME.with(|n| n.borrow_mut().take())
    }

    thread_local! {
        static SHARED_MAIN_TRIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static SHARED_REPLACED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// How many times this thread's shared-mode calls have tried the main
    /// lock (each open, lock and identity check counts once).
    pub fn shared_main_tries() -> u64 {
        SHARED_MAIN_TRIES.with(|c| c.get())
    }

    pub(crate) fn count_shared_main_try() {
        SHARED_MAIN_TRIES.with(|c| c.set(c.get() + 1));
    }

    /// Make this thread's next `n` shared-mode tries at the main lock find
    /// the file replaced (as if a compaction renamed a new file over the
    /// path between the open and the lock each time). `0` disarms.
    pub fn set_shared_replaced(n: u64) {
        SHARED_REPLACED.with(|c| c.set(n));
    }

    thread_local! {
        static EUID_OVERRIDE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    }

    /// Make this thread's file-owner checks (the dead compaction temp
    /// files' cleanup) compare against `uid` instead of the effective uid,
    /// so a test can see a file as another user's without root. `None`
    /// restores the real check.
    pub fn set_euid_override(uid: Option<u32>) {
        EUID_OVERRIDE.with(|c| c.set(uid));
    }

    // Read by the Unix owner check only.
    #[cfg(unix)]
    pub(crate) fn euid_override() -> Option<u32> {
        EUID_OVERRIDE.with(|c| c.get())
    }

    thread_local! {
        static PATH_CHECK_FAILURES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// Make this thread's next `n` checks that a handle's path still names
    /// its open file fail with a permission error (RB-008.2), as when the
    /// process has lost access to the path. `0` disarms.
    pub fn set_path_check_failures(n: u64) {
        PATH_CHECK_FAILURES.with(|c| c.set(n));
    }

    /// How many armed path-check failures this thread has left.
    pub fn path_check_failures_left() -> u64 {
        PATH_CHECK_FAILURES.with(|c| c.get())
    }

    pub(crate) fn take_path_check_failure() -> bool {
        PATH_CHECK_FAILURES.with(|c| {
            let n = c.get();
            if n > 0 {
                c.set(n - 1);
            }
            n > 0
        })
    }

    pub(crate) fn take_shared_replaced() -> bool {
        SHARED_REPLACED.with(|c| {
            let n = c.get();
            if n > 0 {
                c.set(n - 1);
            }
            n > 0
        })
    }
}

/// 12.4 step 2a: the shared lock layer, reached directly by its tests
/// (`tests/shared_lock.rs`) until `Mnemo::open_shared` (step 2b) wraps it.
/// Compiled in under `cfg(test)` and the `failpoints` feature only.
///
/// **Not part of the stable public API.**
#[cfg(any(test, feature = "failpoints"))]
#[doc(hidden)]
pub mod __shared {
    use std::path::{Path, PathBuf};

    use crate::shared::{BrainLocks, Call, Held, LockKind};
    use crate::{Result, SharedOptions};

    /// The sidecar directory's suffix and its two file names.
    pub const SUFFIX: &str = crate::shared::testing::SUFFIX;
    pub const INTENT: &str = crate::shared::testing::INTENT;
    pub const LOCK_INFO: &str = crate::shared::testing::LOCK_INFO;
    /// LOCK-2's valve file name.
    pub const VALVE: &str = crate::shared::testing::VALVE;
    /// LOCK-2's threshold: how long a writer waits before it takes the
    /// valve, and how long a reader defers to it.
    pub const VALVE_AFTER: std::time::Duration = crate::shared::testing::VALVE_AFTER;

    /// Whether this build refuses shared mode (Windows, Rust before 1.85).
    pub const WINDOWS_OLD_RENAME: bool = crate::shared::WINDOWS_OLD_RENAME;

    /// `<brain>.mnemo-shared` for a resolved brain path.
    pub fn sidecar_path(brain: &Path) -> PathBuf {
        crate::shared::testing::sidecar_path(brain)
    }

    /// The macOS synced-folder rule, as a pure function.
    pub fn classify_synced(path: &Path, home: &Path) -> Option<String> {
        crate::shared::testing::classify_synced(path, home)
    }

    /// Whether a Linux `statfs` magic number is allowed.
    pub fn linux_fs_allowed(magic: u32) -> bool {
        crate::shared::testing::linux_fs_allowed(magic)
    }

    /// The lock layer for one brain.
    #[derive(Debug)]
    pub struct Locks(BrainLocks);

    impl Locks {
        pub fn new(path: &Path, opts: &SharedOptions) -> Result<Self> {
            BrainLocks::new(path, opts).map(Locks)
        }
        /// A plain long operation's layer, which never creates the sidecar.
        pub fn for_plain(path: &Path, opts: &SharedOptions) -> Result<Self> {
            BrainLocks::for_plain(path, opts).map(Locks)
        }
        /// LOCK-2: how many times this layer's writers took the valve.
        pub fn valve_takes(&self) -> u64 {
            self.0.valve_takes()
        }
        pub fn shared(&mut self, opts: &SharedOptions) -> Result<Lock> {
            let mut call = Call::new(opts.deadline, opts.cancel.as_ref());
            self.0.acquire(LockKind::Shared, &mut call).map(Lock)
        }
        pub fn exclusive(&mut self, opts: &SharedOptions) -> Result<Lock> {
            let mut call = Call::new(opts.deadline, opts.cancel.as_ref());
            self.0.acquire(LockKind::Exclusive, &mut call).map(Lock)
        }
        pub fn has_sidecar(&self) -> bool {
            self.0.has_sidecar()
        }
        pub fn sidecar_path(&self) -> Option<PathBuf> {
            self.0.sidecar_path().map(Path::to_path_buf)
        }
        pub fn notices(&self) -> Vec<String> {
            self.0.notices().to_vec()
        }
    }

    /// One call's main lock; dropping it unlocks.
    pub struct Lock(Held);

    impl Lock {
        pub fn announce(&mut self, op: &str) {
            self.0.announce(op)
        }
        pub fn file(&self) -> &std::fs::File {
            self.0.file()
        }
    }
}

/// WAL entry points for the PERF-1 allocation test
/// (`tests/wal_recover_alloc.rs`), which needs its own global allocator and
/// so can't live in this `forbid(unsafe_code)` crate. Not a stable API.
#[doc(hidden)]
pub mod __wal {
    /// Page size of the WAL region.
    pub const PAGE_SIZE: usize = crate::format::PAGE_SIZE;

    /// One WAL frame: a home page number and its page image.
    pub type Frame = (u64, Vec<u8>);

    /// Bytes a transaction of `n` page frames occupies.
    pub fn txn_byte_len(n: usize) -> u64 {
        crate::wal::txn_byte_len(n, PAGE_SIZE)
    }

    /// Commit `frames` as transaction `txn_id` at the start of a region.
    pub fn commit(
        file: &mut std::fs::File,
        wal_pages: u64,
        txn_id: u64,
        frames: &[Frame],
    ) -> crate::Result<()> {
        crate::wal::commit(file, 0, wal_pages, txn_id, frames)
    }

    /// Run open-time recovery over a region starting at page 0; returns the
    /// frames to replay, if any.
    pub fn recover(
        file: &mut std::fs::File,
        wal_pages: u64,
        wal_seq: u64,
    ) -> crate::Result<Option<Vec<Frame>>> {
        crate::wal::recover(file, 0, wal_pages, wal_seq)
    }
}

/// Internal parse surfaces exposed for cargo-fuzz targets (Phase 1.2).
///
/// **Not part of the stable public API.** Each function feeds an
/// arbitrary byte slice into a parse/decode path that a hostile
/// `.mnemo` file (or a hostile MCP client) can send us, and returns
/// `Result<()>` so a fuzz target only asserts "no panic." Marked
/// `#[doc(hidden)]` so `cargo doc` doesn't advertise it; do not import
/// from application code.
#[doc(hidden)]
pub mod __fuzz {
    /// Parse a `.mnemo` header page (page 0, plaintext) from arbitrary
    /// bytes. This is the pre-passphrase attack surface — a hostile
    /// file hits it before any DEK exists.
    pub fn parse_header(bytes: &[u8]) -> crate::Result<()> {
        crate::format::Header::from_page(bytes).map(|_| ())
    }

    /// Replay the WAL scan over an arbitrary byte region. Delegates
    /// to [`crate::wal::recover_bytes`]; a corrupt / truncated /
    /// adversarial region must return `Err` or `Ok(None/Some(_))`,
    /// never panic.
    pub fn wal_recover_bytes(region: &[u8], wal_seq: u64) -> crate::Result<()> {
        crate::wal::recover_bytes(region, wal_seq).map(|_| ())
    }

    /// Decode a `Memory` record body from arbitrary bytes.
    pub fn decode_memory(bytes: &[u8]) -> crate::Result<()> {
        rmp_serde::from_slice::<crate::Memory>(bytes)
            .map(|_| ())
            .map_err(|e| crate::MnemoError::Serialize(e.to_string()))
    }

    /// FMT-9e: decode a v9 `Memory` record body from arbitrary bytes: a
    /// zstd frame (a compressed thread turn) is decompressed first, under
    /// the same content-size bound the store applies.
    pub fn decode_v9_memory(bytes: &[u8]) -> crate::Result<()> {
        let plain = crate::store::plain_record(bytes)?;
        rmp_serde::from_slice::<crate::Memory>(&plain)
            .map(|_| ())
            .map_err(|e| crate::MnemoError::Serialize(e.to_string()))
    }

    /// Decode a `CacheEntry` record body from arbitrary bytes. Type is
    /// `pub(crate)`, so this wrapper hides it behind a unit return.
    pub fn decode_cache_entry(bytes: &[u8]) -> crate::Result<()> {
        rmp_serde::from_slice::<crate::result_cache::CacheEntry>(bytes)
            .map(|_| ())
            .map_err(|e| crate::MnemoError::Serialize(e.to_string()))
    }

    /// Decode a cache-directory page-run body (a `Vec<CacheDirectoryEntry>`)
    /// from arbitrary bytes.
    pub fn decode_cache_directory(bytes: &[u8]) -> crate::Result<()> {
        rmp_serde::from_slice::<Vec<crate::result_cache::CacheDirectoryEntry>>(bytes)
            .map(|_| ())
            .map_err(|e| crate::MnemoError::Serialize(e.to_string()))
    }

    /// RB-015.2 (v0.19.1): decode a v9 index run body in layout 2 (the
    /// bytes after its layout byte) from arbitrary bytes. When it decodes,
    /// the index is queried, changed and written again, and what it writes
    /// must decode: none of it may panic.
    pub fn decode_index_layout2(bytes: &[u8]) -> crate::Result<()> {
        let idx = crate::index::IvfPqIndex::read_layout2(&mut &bytes[..], bytes.len() as u64)?;
        exercise_index(idx)
    }

    /// RB-015.2: [`decode_index_layout2`] on a valid layout-2 body (a small
    /// index built once) with `edits` applied, so the fuzzer starts from a
    /// well-formed run. Each 3 bytes are a little-endian `u16` offset (taken
    /// modulo the body's length) and a byte XORed in there; a last byte or
    /// two cut the body to that fraction of its length (out of 256 or 65536).
    pub fn mutate_index_layout2(edits: &[u8]) -> crate::Result<()> {
        static BASE: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let base = BASE.get_or_init(|| {
            let vecs: Vec<(u128, Vec<f32>)> = (0..300u32)
                .map(|i| {
                    let x = i as f32;
                    (
                        i as u128 + 1,
                        vec![
                            1.0 + (x * 0.37).sin(),
                            (x * 0.11).cos(),
                            (x * 0.07).sin(),
                            0.5,
                        ],
                    )
                })
                .collect();
            let items: Vec<(u128, &[f32])> = vecs.iter().map(|(i, v)| (*i, v.as_slice())).collect();
            let idx = crate::index::IvfPqIndex::build(4, &items, crate::IndexConfig::default())
                .expect("the seed index builds");
            let mut out = Vec::new();
            idx.write_layout2(&mut out);
            out
        });
        let mut body = base.clone();
        let mut chunks = edits.chunks_exact(3);
        for e in chunks.by_ref() {
            let at = u16::from_le_bytes([e[0], e[1]]) as usize % body.len();
            body[at] ^= e[2];
        }
        match chunks.remainder() {
            [c] => body.truncate(body.len() * *c as usize / 256),
            [a, b] => body.truncate(body.len() * u16::from_le_bytes([*a, *b]) as usize / 65536),
            _ => {}
        }
        decode_index_layout2(&body)
    }

    fn exercise_index(mut idx: crate::index::IvfPqIndex) -> crate::Result<()> {
        let dims = idx.dims();
        if dims == 0 || dims > 4096 {
            return Ok(());
        }
        let q = vec![0.5f32; dims];
        let _ = idx.query(&q, None, None);
        let first = idx.ids().next();
        idx.add(u128::MAX - 1, &q);
        if let Some(id) = first {
            idx.remove(id);
        }
        let _ = idx.query(&q, Some(2), Some(8));
        let mut out = Vec::new();
        idx.write_layout2(&mut out);
        crate::index::IvfPqIndex::read_layout2(&mut &out[..], out.len() as u64)
            .expect("an index this build wrote decodes again");
        Ok(())
    }

    /// Parse a single MCP stdio JSON-RPC request line. Malformed
    /// input returns `Err(String)`; the fuzz target only asserts
    /// no panic and that the server would not die on this line.
    pub fn parse_mcp_request_line(line: &str) -> Result<(), String> {
        crate::mcp::__fuzz_parse_request_line(line)
    }

    /// v0.22.0 (`RB-021.3`): outer sealed `MNSYNC1` envelope decode (length,
    /// power-of-two, 65B header AAD, AES-256-GCM verify).
    pub fn decode_sync_envelope_outer(bytes: &[u8]) -> crate::Result<()> {
        crate::sync::envelope::fuzz::decode_outer(bytes)
    }

    /// v0.22.0 (`RB-021.3`): inner post-AEAD `MNSYNC1` payload decode
    /// (`compressed_len`, zero-padding, streaming zstd 128 MiB cap, named-map
    /// MessagePack payload, visibility and vector checks).
    pub fn decode_sync_envelope_inner(bytes: &[u8]) -> crate::Result<()> {
        crate::sync::envelope::fuzz::decode_inner(bytes)
    }
}
