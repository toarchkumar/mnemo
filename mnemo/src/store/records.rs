//! v9 internals and the record path: page allocation, packed record pages, the fp16 vector column, BM25 glue, turn compression, and put().

use super::*;

/// FMT-9b.2: `RowV9::rec_slot` of a record too big for a packed page; it
/// owns `page_count` whole pages from `start_page`, as in v8.
pub(super) const REC_SPAN: u16 = u16::MAX;
/// FMT-9b.2: `kind` byte of a packed record page.
pub(super) const PAGE_KIND_RECORD: u8 = 1;
/// FMT-9b.2: bytes of a packed record page available to slots and data.
pub(super) const REC_PAGE_CAP: usize = PAYLOAD - veccol::PAGE_HEADER;
/// FMT-9b.2: bytes per slot-directory entry (offset u16, length u16).
pub(super) const REC_SLOT_BYTES: usize = 4;
/// FMT-9b.2: thread-archive chunk size on v9. A chunk plus its record's
/// metadata (~200 B) then fits one packed page (the FMT-9a measurement:
/// 8 KB chunks spill into a second page almost every time, 300 MB vs
/// 212 MB for the 50K-turn profile).
pub(super) const V9_TURN_CHUNK_BYTES: usize = 7_900;

/// FMT-9e: the zstd frame magic. A v9 record body is either a MessagePack
/// `Memory` (which always starts with an array marker, `0x9_` or
/// `0xdc`/`0xdd`) or, for a compressed thread turn, a zstd frame, so the
/// first four bytes tell them apart without a row flag.
pub(super) const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// FMT-9e: zstd level for turn records (the FMT-9a measurement: 2.15× on
/// this repo's Markdown at level 3).
pub(super) const TURN_ZSTD_LEVEL: i32 = 3;
/// FMT-9e: turn records shorter than this stay uncompressed (a frame's
/// overhead eats the gain on a one-line turn).
pub(super) const TURN_ZSTD_MIN_BYTES: usize = 256;
/// FMT-9e: the largest decompressed record accepted. A turn record is a
/// chunk of at most [`V9_TURN_CHUNK_BYTES`] plus its metadata, so this is
/// a generous bound, not a size limit anyone meets; it stops a damaged
/// (but authenticated) frame from asking for a large allocation. The frame's
/// declared size is checked before anything is allocated. 1 MiB since
/// v0.12.2 (RB-001.26); it was 64 MiB, four times the whole mobile vector
/// budget, for records of under 8 KB.
pub(super) const RECORD_PLAIN_MAX: u64 = 1 << 20;

/// FMT-9e: at most this many aged turns are compressed per commit, so a
/// commit's extra work stays bounded (like the vacuum).
pub(super) const COLD_TURNS_PER_COMMIT: usize = 256;

/// FMT-9e: is turn-record compression on? Always, unless the dev switch
/// `MNEMO_DEV_TURN_ZSTD=0` turns it off for an A/B measurement (read once
/// per process). Reading never depends on it. The switch is compiled only
/// with `dev-hooks` (HOOKS-1): a release build always compresses.
#[cfg(feature = "dev-hooks")]
pub(super) fn turn_zstd_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MNEMO_DEV_TURN_ZSTD").as_deref() != Ok("0"))
}

/// FMT-9e: turn-record compression is always on in a release build.
#[cfg(not(feature = "dev-hooks"))]
pub(super) fn turn_zstd_enabled() -> bool {
    true
}

/// FMT-9e / v0.33.0: compress a v9 record body (turn or fact) before page
/// encryption. Each record is its own zstd frame with no dictionary and no
/// compression history from any other record, so how densely one record
/// compresses says nothing about another's content (zero cross-record
/// CRIME/BREACH surface). Kept only when strictly smaller than the plain body.
pub(super) fn compress_record_body(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() < TURN_ZSTD_MIN_BYTES || !turn_zstd_enabled() {
        return bytes;
    }
    let c = ZSTD_COMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = zstd::bulk::Compressor::new(TURN_ZSTD_LEVEL).ok();
        }
        let out = slot.as_mut().and_then(|z| z.compress(&bytes).ok());
        if out.is_none() {
            // Never reuse a context a call failed on.
            *slot = None;
        }
        out
    });
    match c {
        Some(c) if c.len() < bytes.len() => c,
        _ => bytes,
    }
}

/// FMT-9e: compress a v9 thread-turn record body (delegates to
/// [`compress_record_body`]).
pub(super) fn compress_turn_record(bytes: Vec<u8>) -> Vec<u8> {
    compress_record_body(bytes)
}

// FMT-9e: one zstd context of each kind per thread, made on first use and
// reused for every record (a fresh context per record made reads about 15%
// slower). Only the one-shot (`bulk`) calls use them, and each call starts
// a new frame from a reset session, so no state crosses records; a context
// a call failed on is dropped, not reused (cf. RUSTSEC-2026-0391, which
// affected the stream API's `with_context`; zstd 0.13.4 carries its fix).
// One-shot calls size their tables to the record, so a context stays small.
thread_local! {
    static ZSTD_COMPRESSOR: std::cell::RefCell<Option<zstd::bulk::Compressor<'static>>> =
        const { std::cell::RefCell::new(None) };
    static ZSTD_DECOMPRESSOR: std::cell::RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { std::cell::RefCell::new(None) };
}

/// FMT-9e: the plain body of a v9 record: decompressed when it's a zstd
/// frame, borrowed as is otherwise. The frame must state its content size,
/// and that size must be at most [`RECORD_PLAIN_MAX`].
pub(crate) fn plain_record(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
    if !bytes.starts_with(&ZSTD_MAGIC) {
        return Ok(std::borrow::Cow::Borrowed(bytes));
    }
    let bad = |why: &str| MnemoError::Invalid(format!("compressed record: {why}"));
    let size = match zstd::zstd_safe::get_frame_content_size(bytes) {
        Ok(Some(n)) if n <= RECORD_PLAIN_MAX => n as usize,
        Ok(Some(_)) => return Err(bad("too large")),
        _ => return Err(bad("no content size")),
    };
    let out = ZSTD_DECOMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(zstd::bulk::Decompressor::new().map_err(|e| bad(&e.to_string()))?);
        }
        let out = match slot.as_mut() {
            Some(z) => z.decompress(bytes, size).map_err(|e| bad(&e.to_string())),
            None => Err(bad("no context")),
        };
        if out.is_err() {
            // Never reuse a context a call failed on.
            *slot = None;
        }
        out
    })?;
    if out.len() != size {
        return Err(bad("length mismatch"));
    }
    Ok(std::borrow::Cow::Owned(out))
}

/// FMT-9c.2: pick the sparse pages (`(page, live rows)`, in page order) one
/// commit's vacuum folds in: at most [`VACUUM_PAGES_PER_COMMIT`] pages and
/// [`VACUUM_MAX_ROWS`] rows.
pub(super) fn vacuum_pick(sparse: Vec<(u64, usize)>) -> Vec<u64> {
    let mut rows = 0usize;
    let mut out = Vec::new();
    for (p, n) in sparse {
        if out.len() == VACUUM_PAGES_PER_COMMIT {
            break;
        }
        if rows + n > VACUUM_MAX_ROWS {
            continue;
        }
        rows += n;
        out.push(p);
    }
    out
}

/// FMT-9b.2: encode a packed record page: the header, the slot directory,
/// then the records in slot order.
pub(super) fn encode_record_page(gen: u64, recs: &[&[u8]]) -> Vec<u8> {
    let dir = recs.len() * REC_SLOT_BYTES;
    let data: usize = recs.iter().map(|r| r.len()).sum();
    let mut out = Vec::with_capacity(veccol::PAGE_HEADER + dir + data);
    out.extend_from_slice(&[PAGE_KIND_RECORD, 0, 0, 0]);
    out.extend_from_slice(&(recs.len() as u16).to_le_bytes());
    out.extend_from_slice(&((dir + data) as u16).to_le_bytes());
    out.extend_from_slice(&gen.to_le_bytes());
    let mut off = veccol::PAGE_HEADER + dir;
    for r in recs {
        out.extend_from_slice(&(off as u16).to_le_bytes());
        out.extend_from_slice(&(r.len() as u16).to_le_bytes());
        off += r.len();
    }
    for r in recs {
        out.extend_from_slice(r);
    }
    out
}

/// FMT-9b.2: the bytes of slot `slot` of a packed record page.
pub(super) fn record_slot(page: &[u8], slot: u16) -> Result<Vec<u8>> {
    let bad = || MnemoError::Invalid("malformed record page".into());
    if page.len() < veccol::PAGE_HEADER || page[0] != PAGE_KIND_RECORD {
        return Err(bad());
    }
    let n = u16::from_le_bytes([page[4], page[5]]);
    if slot >= n {
        return Err(bad());
    }
    let d = veccol::PAGE_HEADER + slot as usize * REC_SLOT_BYTES;
    let dir = page.get(d..d + REC_SLOT_BYTES).ok_or_else(bad)?;
    let off = u16::from_le_bytes([dir[0], dir[1]]) as usize;
    let len = u16::from_le_bytes([dir[2], dir[3]]) as usize;
    page.get(off..off + len).map(|b| b.to_vec()).ok_or_else(bad)
}

/// FMT-9d: the BM25 manifest run: tokenizer, the next document id, and the
/// segment runs (oldest first).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub(super) struct Bm25Manifest {
    pub(super) tokenizer: u8,
    pub(super) next_doc: u32,
    pub(super) segments: Vec<(u64, u64, u64, u64)>,
    /// Documents each segment was written with (live or not since).
    #[serde(default)]
    pub(super) seg_docs: Vec<u32>,
}

impl Default for Bm25Manifest {
    fn default() -> Self {
        Bm25Manifest {
            tokenizer: text::TOKENIZER_V1,
            next_doc: 1,
            segments: Vec::new(),
            seg_docs: Vec::new(),
        }
    }
}

/// FMT-9d: live documents: `doc -> (row, length)`, their count and mean
/// length. Rebuilt from the rows after any write.
#[derive(Debug, Default)]
pub(super) struct DocStats {
    pub(super) docs: std::collections::HashMap<u32, (usize, u16)>,
    pub(super) avgdl: f32,
    /// FMT-9f: the sum of the live documents' lengths, so `put` and
    /// `delete` keep `avgdl` current without a rescan of the rows.
    pub(super) total: u64,
}

impl DocStats {
    /// FMT-9f: drop document `doc` (if live) and keep `avgdl` current.
    pub(super) fn remove(&mut self, doc: u32) {
        if let Some((_, len)) = self.docs.remove(&doc) {
            self.total = self.total.saturating_sub(len as u64);
            self.refresh();
        }
    }

    /// FMT-9f: add document `doc` at catalog row `row`.
    pub(super) fn insert(&mut self, doc: u32, row: usize, len: u16) {
        if let Some((_, old)) = self.docs.insert(doc, (row, len)) {
            self.total = self.total.saturating_sub(old as u64);
        }
        self.total += len as u64;
        self.refresh();
    }

    pub(super) fn refresh(&mut self) {
        self.avgdl = if self.docs.is_empty() {
            1.0
        } else {
            self.total as f32 / self.docs.len() as f32
        };
    }
}

/// FMT-9d: the handle's BM25 state.
#[derive(Debug, Default)]
pub(super) struct Bm25State {
    pub(super) manifest: Bm25Manifest,
    /// Per segment, its dict, once loaded (resident; postings stay on disk).
    pub(super) dicts: Option<Vec<Vec<text::DictEntry>>>,
    /// Documents written since the last commit, which writes them as a
    /// new segment.
    pub(super) pending: Vec<(u32, Vec<(String, u8)>)>,
    pub(super) stats: Option<DocStats>,
    /// Documents in the segment the current flush is merging.
    pub(super) merged_docs: u32,
    /// TOK-1: the tokenizers the pending documents were split with (`None`
    /// with none pending), so their segment carries the right mark.
    pub(super) pending_tokens: Option<text::SegmentTokens>,
    /// TOK-1, tests only: write as a build before v0.15 does (tokenizer 1,
    /// unmarked segments), whatever the index holds.
    #[cfg(feature = "dev-hooks")]
    pub(super) like_older_build: bool,
    /// TOK-1, tests only: write segments without their mark, keeping the
    /// tokenizer (to check that the mark doesn't move any score).
    #[cfg(feature = "dev-hooks")]
    pub(super) unmarked: bool,
}

/// FMT-9d: a manifest's segment runs and their document counts.
pub(super) type Bm25Segments = (Vec<(u64, u64, u64, u64)>, Vec<u32>);

/// FMT-9d: segments past this many are merged into one by the next commit.
pub(super) const BM25_MAX_SEGMENTS: usize = 8;

/// MOBILE-2d: does recall score this row's vector? Live rows that aren't
/// superseded, thread turns, essence items or thread links. The resident
/// column is sized by these rows (not by the whole catalog) and filled
/// only with them.
pub(super) fn scored_row(e: &CatalogEntry) -> bool {
    !e.deleted
        && e.v9.is_some_and(|r| {
            r.flags & ROW_SUPERSEDED == 0
                && !matches!(
                    r.kind,
                    ROW_KIND_TURN | ROW_KIND_ESSENCE | ROW_KIND_THREAD_LINK | ROW_KIND_COORDINATION
                )
        })
}

/// v0.33.0: rows that store 0 vector bytes on v9 (`vec_page == 0`):
/// non-semantic bookkeeping/coordination kinds (never queried by vector
/// similarity) plus thread turns when `embed_turns` is `false`.
pub(super) fn is_vectorless_row(kind: u8, embed_turns: bool) -> bool {
    matches!(
        kind,
        ROW_KIND_COORDINATION | ROW_KIND_THREAD_LINK | ROW_KIND_ESSENCE
    ) || (kind == ROW_KIND_TURN && !embed_turns)
}

/// FMT-9d: is this row keyword-indexed? Facts and onboarding records;
/// thread turns, essence items and links stay out (FMT-9a: turn postings
/// would be 3× all the fact data).
pub(super) fn bm25_kind(kind: u8) -> bool {
    kind == ROW_KIND_FACT || kind == ROW_KIND_ONBOARDING
}

/// FMT-9d: read `len` bytes at byte `off` of a page run.
pub(super) fn read_run_range(
    pager: &mut Pager,
    ptr: RunPtr,
    off: u64,
    len: u64,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len as usize);
    if len == 0 {
        return Ok(out);
    }
    if off + len > ptr.len {
        return Err(MnemoError::Invalid("BM25 range past its run".into()));
    }
    let p = PAYLOAD as u64;
    let (first, last) = (off / p, (off + len - 1) / p);
    for i in first..=last {
        let page = pager.read_page(ptr.start + i, ptr.gen)?;
        let lo = if i == first { (off % p) as usize } else { 0 };
        let hi = if i == last {
            ((off + len - 1) % p) as usize + 1
        } else {
            PAYLOAD
        };
        out.extend_from_slice(&page[lo..hi]);
    }
    Ok(out)
}

/// FMT-9d: a segment's dict (the `[u32 len][dict]` head of its run).
pub(super) fn load_segment_dict(pager: &mut Pager, ptr: RunPtr) -> Result<Vec<text::DictEntry>> {
    let head = read_run_range(pager, ptr, 0, 4)?;
    let n = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as u64;
    let bytes = read_run_range(pager, ptr, 4, n)?;
    rmp_serde::from_slice(&bytes).map_err(|e| MnemoError::Serialize(e.to_string()))
}

/// FMT-9d: a term's postings in one segment (empty when absent).
pub(super) fn segment_postings(
    pager: &mut Pager,
    ptr: RunPtr,
    dict: &[text::DictEntry],
    term: &str,
) -> Result<Vec<(u32, u8)>> {
    let Ok(i) = dict.binary_search_by(|e| e.term.as_str().cmp(term)) else {
        return Ok(Vec::new());
    };
    let head = read_run_range(pager, ptr, 0, 4)?;
    let base = 4 + u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as u64;
    let e = &dict[i];
    let bytes = read_run_range(pager, ptr, base + e.off as u64, e.len as u64)?;
    text::decode_postings(&bytes)
}

/// FMT-9d: load the BM25 manifest (an empty pointer yields a fresh one).
pub(super) fn load_bm25_manifest(pager: &mut Pager, ptr: RunPtr) -> Result<Bm25Manifest> {
    if ptr.is_empty() {
        return Ok(Bm25Manifest::default());
    }
    let buf = read_run_bytes(pager, ptr.start, ptr.pages, ptr.len, ptr.gen)?;
    let m: Bm25Manifest =
        rmp_serde::from_slice(&buf).map_err(|e| MnemoError::Serialize(e.to_string()))?;
    if m.tokenizer != text::TOKENIZER_V1 {
        return Err(MnemoError::Invalid(format!(
            "BM25 tokenizer {} is newer than this build understands",
            m.tokenizer
        )));
    }
    Ok(m)
}

/// FMT-9b.2: the handle's view of packed record pages.
#[derive(Debug, Default)]
pub(super) struct RecPages {
    /// Rows whose records aren't on a page yet; the next flush packs them.
    pub(super) hot: std::collections::HashMap<usize, Vec<u8>>,
    /// Rows to pack, in order (may repeat; the flush skips repeats).
    pub(super) pending: Vec<usize>,
    /// Packed page → the live rows on it.
    pub(super) page_rows: std::collections::HashMap<u64, Vec<usize>>,
}

impl RecPages {
    pub(super) fn from_catalog(catalog: &[CatalogEntry]) -> RecPages {
        let mut recs = RecPages::default();
        for (i, e) in catalog.iter().enumerate() {
            if e.deleted || e.start_page == 0 {
                continue;
            }
            if let Some(r) = e.v9 {
                if r.rec_slot != REC_SPAN {
                    recs.page_rows.entry(e.start_page).or_default().push(i);
                }
            }
        }
        recs
    }
}

// --- A v9 row's flags byte ---------------------------------------------------
// One bit each, never shared. New bits are no format change: an older build
// ignores a bit it doesn't know (RB-013.3: before v0.17.0 the private bit
// was 8, the settled bit too; no released build wrote it there).

/// Any kind: superseded by a newer keyed version (`_mnemo.superseded_by`).
pub(super) const ROW_SUPERSEDED: u8 = 1;
/// Any kind: the record has a TTL (`expires_at` is set).
pub(super) const ROW_HAS_TTL: u8 = 2;
/// Any kind: shared scope.
pub(super) const ROW_SHARED: u8 = 4;
/// FMT-9e, thread turns only: the turn's record compression is settled:
/// stored as a zstd frame, or tried and not worth it. Unsettled turns are
/// plain and get compressed once they're older than the handle's
/// `turn_compress_after` (see [`Mnemo::set_turn_compress_after`]).
pub(super) const ROW_SETTLED: u8 = 8;
/// 13a (13.5), any kind but a turn: `_mnemo.visibility = public`. Neither
/// this nor [`ROW_PRIVATE`]: team.
pub(super) const ROW_PUBLIC: u8 = 16;
/// 13a (13.6), any kind: the record has `_mnemo.review_by`, so `stale`
/// reads it.
pub(super) const ROW_REVIEW: u8 = 32;
/// 13a (13.5), any kind but a turn: `_mnemo.visibility = private`.
pub(super) const ROW_PRIVATE: u8 = 64;

/// 13a (13.5): whether a row's visibility bits are in `v`. A turn is never
/// private here (its rows carry no visibility bits), whatever its flags.
pub(super) fn row_visible(kind: u8, flags: u8, v: crate::memory::VisibilitySet) -> bool {
    if kind == ROW_KIND_TURN {
        return v.team;
    }
    if flags & ROW_PRIVATE != 0 {
        v.private
    } else if flags & ROW_PUBLIC != 0 {
        v.public
    } else {
        v.team
    }
}

pub(super) const ROW_KIND_FACT: u8 = 0;
pub(super) const ROW_KIND_TURN: u8 = 1;
pub(super) const ROW_KIND_ESSENCE: u8 = 2;
pub(super) const ROW_KIND_THREAD_LINK: u8 = 3;
pub(super) const ROW_KIND_ONBOARDING: u8 = 4;
/// 13a: a message, task, claim or presence record (`COORDINATION_KINDS`).
/// A new value of the same `u8`, so no format change; an older build reads
/// such a row as a fact.
pub(super) const ROW_KIND_COORDINATION: u8 = 5;

/// 32-bit FNV-1a over `parts` (separated), never `0` ("none" in a row).
pub(super) fn fnv1a32(parts: &[&[u8]]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h ^= 0xff;
            h = h.wrapping_mul(0x0100_0193);
        }
        for &b in p.iter() {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
    }
    h.max(1)
}

pub(super) fn memory_type_code(t: MemoryType) -> u8 {
    match t {
        MemoryType::Episodic => 0,
        MemoryType::Semantic => 1,
        MemoryType::Procedural => 2,
        MemoryType::Working => 3,
    }
}

/// FMT-9b: a memory's row tags and scoring inputs (the vector location is
/// filled in when its column entry is written).
pub(super) fn row_tags(m: &Memory) -> RowV9 {
    let kind = match meta_str(m, MNEMO_META_KIND) {
        Some(MNEMO_META_KIND_TURN) => ROW_KIND_TURN,
        Some(MNEMO_META_KIND_ESSENCE) => ROW_KIND_ESSENCE,
        Some(
            MNEMO_META_KIND_THREAD_LINK
            | MNEMO_META_KIND_COMMIT_EVENT
            | crate::policy::MNEMO_META_KIND_POLICY
            | super::links::MNEMO_META_KIND_CANONICAL_LINK,
        ) => ROW_KIND_THREAD_LINK,
        _ if is_coordination(m) => ROW_KIND_COORDINATION,
        _ if is_onboarding(m) => ROW_KIND_ONBOARDING,
        _ => ROW_KIND_FACT,
    };
    let mut flags = 0u8;
    if m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY) {
        flags |= ROW_SUPERSEDED;
    }
    if m.ttl_secs.is_some() {
        flags |= ROW_HAS_TTL;
    }
    if m.scope == Scope::Shared {
        flags |= ROW_SHARED;
    }
    match crate::memory::visibility_of(m) {
        "private" => flags |= ROW_PRIVATE,
        "public" => flags |= ROW_PUBLIC,
        _ => {}
    }
    if m.metadata.contains_key(crate::memory::MNEMO_META_REVIEW_BY) {
        flags |= ROW_REVIEW;
    }
    let key_hash = meta_str(m, MNEMO_META_KEY).map_or(0, |k| {
        let slot = Mnemo::key_slot_for(m, k);
        fnv1a32(&[
            slot.scope_owner.as_deref().unwrap_or("").as_bytes(),
            slot.key.as_bytes(),
        ])
    });
    RowV9 {
        kind,
        flags,
        memory_type: memory_type_code(m.memory_type),
        // 13a: a claim's or presence record's row carries the hash of its
        // topic or agent here instead (they have no thread), so a lookup
        // decrypts only its candidates. No format change: an older build
        // reads it as a thread hash that its decrypted check rejects.
        thread_hash: if kind == ROW_KIND_COORDINATION {
            super::coordination::locator_hash(m)
        } else {
            meta_str(m, MNEMO_META_THREAD).map_or(0, |t| fnv1a32(&[t.as_bytes()]))
        },
        key_hash,
        agent_hash: fnv1a32(&[m.agent_id.as_bytes()]),
        created_at: m.created_at,
        importance: m.importance,
        expires_at: m.ttl_secs.map_or(0, |t| m.created_at.saturating_add(t)),
        ..RowV9::default()
    }
}

/// v0.33.0: whether `v` is the axis-neutral sentinel unit vector (`1/sqrt(d)`
/// in every component, used by vectorless bookkeeping rows and BM25-only turns).
pub(super) fn is_sentinel_f32(v: &[f32]) -> bool {
    let Some(&first) = v.first() else {
        return false;
    };
    let want = 1.0 / (v.len() as f32).sqrt();
    v.iter().all(|&x| (x - first).abs() < 1e-4) && (first - want).abs() < 2e-3
}

fn is_sentinel_fp16(h: &[u16]) -> bool {
    let Some(&first) = h.first() else {
        return false;
    };
    let want = 1.0 / (h.len() as f32).sqrt();
    h.iter().all(|&x| x == first) && (veccol::f16_to_f32(first) - want).abs() < 1e-3
}

/// FMT-9b: the handle's view of the fp16 vector column.
#[derive(Debug, Default)]
pub(super) struct VecColumn {
    /// Resident fp16 values by catalog row (`rows × dims`), once loaded.
    pub(super) data: Vec<u16>,
    pub(super) norms: Vec<f32>,
    /// Which rows of `data` are filled. The column is allocated zeroed for
    /// every row (the OS maps those pages lazily) and filled a vector page
    /// at a time as recall touches rows, so the first recall reads only the
    /// pages its candidates live on.
    pub(super) have: Vec<bool>,
    pub(super) resident: bool,
    /// MOBILE-2d: the scored rows ([`scored_row`]) when the column went
    /// resident, plus scored rows staged since. Deletes and supersedes
    /// don't lower it until the next reopen, so it can only overstate the
    /// column's size.
    pub(super) scored_rows: usize,
    /// Rows whose entries aren't on a page yet; the next flush writes them.
    /// A row here has no page entry (its old one was released).
    pub(super) hot: std::collections::HashMap<usize, (Vec<u16>, f32)>,
    /// Rows to write, in order (may repeat; the flush skips repeats).
    pub(super) pending: Vec<usize>,
    /// v0.33.0: vectorless rows staged to share the single file-wide sentinel
    /// vector slot `(sentinel_page, slot 0, sentinel_gen)` on flush — 0 extra
    /// vector bytes per row while remaining 100% readable/verifiable by older
    /// v9 binaries (`v0.11..v0.32.x`).
    pub(super) pending_sentinel: Vec<usize>,
    /// Cached `(page, gen)` of this file's shared 1-entry sentinel vector page
    /// (verified live in `page_rows` before reuse).
    pub(super) sentinel_page: Option<(u64, u64)>,
    /// Vector page → the live rows whose entries it holds.
    pub(super) page_rows: std::collections::HashMap<u64, Vec<usize>>,
}

impl VecColumn {
    pub(super) fn from_catalog(catalog: &[CatalogEntry]) -> VecColumn {
        let mut col = VecColumn::default();
        for (i, e) in catalog.iter().enumerate() {
            if e.deleted {
                continue;
            }
            if let Some(r) = e.v9 {
                if r.vec_page != 0 {
                    col.page_rows.entry(r.vec_page).or_default().push(i);
                }
            }
        }
        col
    }
}

impl Mnemo {
    /// FMT-9: true for a v9 file (page reuse, generations in the AAD).
    pub(super) fn is_v9(&self) -> bool {
        self.header.version >= VERSION_V9
    }

    /// FMT-9: the generation for pages written now: the id of the
    /// transaction that will commit them, or a lower bound on it (a WAL
    /// relocation inside the next flush can push the commit id higher).
    /// Either way it's strictly greater than the generation any earlier
    /// write to a reused page carried, which is all rollback protection
    /// needs: a page is reused only after the transaction that freed it
    /// committed, and that transaction came after the one that wrote it.
    /// `0` on v8, whose page AAD has no generation.
    ///
    /// Every v9 page is sealed under a generation from here (or, for the
    /// control-plane runs `flush` seals, the same id), so the assertion
    /// below catches a seal that came before the session's or the shared
    /// window's lease (RB-006.11 (a), RB-007.6).
    pub(super) fn write_gen(&self) -> u64 {
        debug_assert!(
            !self.is_v9() || self.gen_leased,
            "a v9 generation handed out before the generation lease"
        );
        if self.is_v9() {
            self.header.wal_seq + 1
        } else {
            0
        }
    }

    /// FMT-9 (a): the oldest retained snapshot's transaction id
    /// (`u64::MAX` when none is retained). Only pages freed at or before it
    /// may be reused.
    pub(super) fn min_snapshot_txn(&self) -> u64 {
        self.manifest
            .iter()
            .map(|s| s.txn_id)
            .min()
            .unwrap_or(u64::MAX)
    }

    /// Allocate `n` contiguous pages. v9 takes them from the free list when
    /// an eligible run fits (freed by a committed transaction, and not
    /// referenced by a retained snapshot); otherwise, and always on v8, the
    /// file grows.
    pub(super) fn alloc_pages(&mut self, n: u64) -> u64 {
        if self.is_v9() {
            let committed = self.header.wal_seq;
            let min_snap = self.min_snapshot_txn();
            if let Some(p) = self.free.alloc(n, committed, min_snap) {
                self.free_dirty = true;
                return p;
            }
        }
        let p = self.header.next_page;
        self.header.next_page += n;
        p
    }

    /// FMT-9 (a): record that the current transaction stopped referencing
    /// `n` pages from `page`. The next commit frees them. No-op on v8,
    /// which never reuses a page.
    pub(super) fn release_pages(&mut self, page: u64, n: u64) {
        if self.is_v9() && n > 0 && page != 0 {
            self.pending_free.push((page, n));
        }
    }

    /// FMT-9d: make sure the live-document stats and the segment dicts are
    /// loaded. Stats come from the rows; dicts from each segment's head.
    pub(super) fn ensure_bm25(&mut self) -> Result<()> {
        self.ensure_bm25_stats();
        self.ensure_bm25_dicts()
    }

    /// FMT-9d: the live-document stats, from the rows (once per handle, or
    /// after a catalog rebase moves rows; `put` and `delete` keep them
    /// current, FMT-9f).
    pub(super) fn ensure_bm25_stats(&mut self) {
        if self.bm25.stats.is_none() {
            let mut docs = std::collections::HashMap::new();
            let mut total = 0u64;
            for (i, e) in self.catalog.iter().enumerate() {
                if e.deleted {
                    continue;
                }
                if let Some(r) = e.v9 {
                    if r.doc != 0 && bm25_kind(r.kind) {
                        docs.insert(r.doc, (i, r.doc_len));
                        total += r.doc_len as u64;
                    }
                }
            }
            let mut stats = DocStats {
                docs,
                avgdl: 1.0,
                total,
            };
            stats.refresh();
            self.bm25.stats = Some(stats);
        }
    }

    /// FMT-9d: the segment dicts, read from each segment's head once; after
    /// that a commit adds or replaces only the segments it wrote (FMT-9f).
    pub(super) fn ensure_bm25_dicts(&mut self) -> Result<()> {
        if self.bm25.dicts.is_none() {
            let mut dicts = Vec::with_capacity(self.bm25.manifest.segments.len());
            for &t in &self.bm25.manifest.segments {
                dicts.push(load_segment_dict(&mut self.pager, tuple_ptr(t))?);
            }
            self.bm25.dicts = Some(dicts);
        }
        Ok(())
    }

    /// TOK-1: the state of the keyword index: tokenizer 1, 2 or mixed,
    /// from the segments' marks and the pending documents. `None` on v8.
    pub(crate) fn keyword_tokenizer(&mut self) -> Result<Option<text::KeywordTokenizer>> {
        if !self.is_v9() {
            return Ok(None);
        }
        self.ensure_bm25_dicts()?;
        let dicts = self.bm25.dicts.as_ref().expect("loaded above");
        let marks = dicts
            .iter()
            .map(|d| text::SegmentTokens::from_first_term(d.first().map(|e| e.term.as_str())))
            .chain(self.bm25.pending_tokens);
        Ok(Some(text::KeywordTokenizer::of(marks)))
    }

    /// TOK-1: the tokenizer a new document or a query uses here.
    pub(super) fn bm25_tokenizer(&mut self) -> Result<text::Tokenizer> {
        #[cfg(feature = "dev-hooks")]
        if self.bm25.like_older_build {
            return Ok(text::Tokenizer::V1);
        }
        Ok(self
            .keyword_tokenizer()?
            .map_or(text::Tokenizer::V1, |k| k.tokenizer()))
    }

    /// FMT-9d: BM25 scores of the live keyword-indexed rows that match
    /// `query`: catalog row → score. Empty on v8 (no keyword index).
    pub(super) fn bm25_scores(
        &mut self,
        query: &str,
        k1: f32,
        b: f32,
    ) -> Result<std::collections::HashMap<usize, f32>> {
        let mut scores: std::collections::HashMap<usize, f32> = std::collections::HashMap::new();
        if !self.is_v9() {
            return Ok(scores);
        }
        self.ensure_bm25()?;
        let tok = self.bm25_tokenizer()?;
        let terms: std::collections::BTreeSet<String> =
            text::tokenize_with(tok, query).into_iter().collect();
        let segs: Vec<RunPtr> = self
            .bm25
            .manifest
            .segments
            .iter()
            .map(|&t| tuple_ptr(t))
            .collect();
        let stats = self.bm25.stats.as_ref().expect("loaded above");
        let dicts = self.bm25.dicts.as_ref().expect("loaded above");
        let n = stats.docs.len();
        for term in &terms {
            let mut posts: Vec<(u32, u8)> = Vec::new();
            for (si, seg) in segs.iter().enumerate() {
                posts.extend(segment_postings(&mut self.pager, *seg, &dicts[si], term)?);
            }
            for (doc, tfs) in &self.bm25.pending {
                if let Ok(i) = tfs.binary_search_by(|(t, _)| t.as_str().cmp(term)) {
                    posts.push((*doc, tfs[i].1));
                }
            }
            posts.retain(|(d, _)| stats.docs.contains_key(d));
            if posts.is_empty() {
                continue;
            }
            let idf = text::idf(n, posts.len());
            for (d, tf) in posts {
                let (row, len) = stats.docs[&d];
                *scores.entry(row).or_default() += text::bm25(tf, idf, len, stats.avgdl, k1, b);
            }
        }
        Ok(scores)
    }

    /// FMT-9d: the next commit's BM25 segment: the pending documents, plus,
    /// past [`BM25_MAX_SEGMENTS`], the small segments (all but the first),
    /// or all of them once the small ones outgrow a tenth of the first.
    /// Dead documents are dropped from merged segments. Returns the segment
    /// bytes and, for a merge, the index from which it replaces the
    /// segments (`None`: it's appended).
    pub(super) fn bm25_next_segment(&mut self) -> Result<Option<(Vec<u8>, Option<usize>)>> {
        if !self.is_v9() || self.bm25.pending.is_empty() {
            return Ok(None);
        }
        let segs: Vec<RunPtr> = self
            .bm25
            .manifest
            .segments
            .iter()
            .map(|&t| tuple_ptr(t))
            .collect();
        // Mostly dead (a mass delete): merge everything, so the dead
        // postings go and the old segments' pages can be reused or cut off.
        // FMT-9f: only the stats; the dicts aren't needed to write a segment.
        self.ensure_bm25_stats();
        let written: u64 = self.bm25.manifest.seg_docs.iter().map(|&d| d as u64).sum();
        let live_docs = self.bm25.stats.as_ref().map_or(0, |s| s.docs.len()) as u64;
        let mostly_dead = !segs.is_empty() && written > 64 && live_docs * 2 < written;
        #[allow(unused_mut)]
        let mut pending_tokens = self.bm25.pending_tokens.unwrap_or(text::SegmentTokens::V1);
        #[cfg(feature = "dev-hooks")]
        if self.bm25.unmarked {
            pending_tokens = text::SegmentTokens::V1;
        }
        if segs.len() < BM25_MAX_SEGMENTS && !mostly_dead {
            return Ok(Some((
                text::build_segment(&self.bm25.pending, pending_tokens)?,
                None,
            )));
        }
        let small: u64 = segs.iter().skip(1).map(|p| p.len).sum();
        let from = if mostly_dead || small * 10 > segs[0].len {
            0
        } else {
            1
        };
        let live: std::collections::HashSet<u32> = self
            .bm25
            .stats
            .as_ref()
            .expect("loaded above")
            .docs
            .keys()
            .copied()
            .collect();
        let mut by_doc: std::collections::BTreeMap<u32, Vec<(String, u8)>> =
            std::collections::BTreeMap::new();
        // TOK-1: the merged segment is tokenizer 2 only if every part was.
        let mut marks: Vec<text::SegmentTokens> = vec![pending_tokens];
        for seg in &segs[from..] {
            let bytes = read_run_bytes(&mut self.pager, seg.start, seg.pages, seg.len, seg.gen)?;
            let n = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
            let dict: Vec<text::DictEntry> = rmp_serde::from_slice(&bytes[4..4 + n])
                .map_err(|e| MnemoError::Serialize(e.to_string()))?;
            marks.push(text::SegmentTokens::from_first_term(
                dict.first().map(|e| e.term.as_str()),
            ));
            let post = &bytes[4 + n..];
            for e in dict {
                let range = e.off as usize..(e.off + e.len) as usize;
                let list = text::decode_postings(post.get(range).ok_or_else(|| {
                    MnemoError::Invalid("BM25 dict entry past its postings".into())
                })?)?;
                for (d, tf) in list {
                    if live.contains(&d) {
                        by_doc.entry(d).or_default().push((e.term.clone(), tf));
                    }
                }
            }
        }
        for (d, tfs) in &self.bm25.pending {
            if live.contains(d) {
                by_doc.insert(*d, tfs.clone());
            }
        }
        let docs: Vec<(u32, Vec<(String, u8)>)> = by_doc.into_iter().collect();
        self.bm25.merged_docs = docs.len() as u32;
        let tokens = text::SegmentTokens::combine(marks).expect("the pending part is there");
        Ok(Some((text::build_segment(&docs, tokens)?, Some(from))))
    }

    /// FMT-9c.3: the generation the persisted index is current to: its
    /// base run's, or its newest delta run's.
    pub(super) fn index_gen_now(&self) -> u64 {
        self.header.index_gen.max(self.header.index_delta.gen)
    }

    /// FMT-9c.3: should this v9 flush persist the index, and how? Every
    /// commit that changed it writes those changes as a delta run (so the
    /// index is never stale after a crash); a build, rebuild, drop or
    /// restore, or a chain past 64 runs or a quarter of the index, writes
    /// the whole index instead. Sets `index_delta_ops` for a delta.
    pub(super) fn plan_index_v9(&mut self) -> bool {
        self.index_delta_ops = None;
        let Some(ann) = self.ann.as_mut() else {
            // Dropped (persisted as "no index"), or not loaded (unchanged).
            return self.dirty_index;
        };
        let ops = ann.take_log();
        let n = ann.len();
        if self.index_rebase {
            return true;
        }
        if ops.is_empty() {
            return false;
        }
        if self.index_chain.len() >= 64 || (self.index_chain_ops + ops.len()) * 4 > n.max(256) {
            return true;
        }
        self.index_delta_ops = Some(ops);
        true
    }

    /// FMT-9c.2: catalog row `idx` changed (v9 writes it in the next
    /// commit's delta run). No-op on v8, which rewrites the whole catalog.
    pub(super) fn touch(&mut self, idx: usize) {
        if self.is_v9() {
            self.dirty_rows.insert(idx);
        }
    }

    /// FMT-9c.2: write this commit's catalog change as a delta run on the
    /// chain, rather than a new base? Not after a restore, not before the
    /// first base, and not once the chain has 64 runs or holds more than a
    /// quarter of the base's rows (the next base then folds it in).
    pub(super) fn catalog_as_delta(&self) -> bool {
        self.is_v9()
            && !self.catalog_rewrite
            && self.header.catalog_pages > 0
            && self.delta_chain.len() < 64
            && (self.delta_rows + self.dirty_rows.len()) * 4 <= self.catalog.len()
    }

    /// FMT-9c.2: before writing a new base, drop deleted rows once they're
    /// more than a quarter of the catalog. Rows move, so the id index and
    /// the page maps are rebuilt, and the resident column reloads lazily.
    /// Runs inside a flush, after packing, when nothing is waiting.
    pub(super) fn compact_tombstones(&mut self) {
        let dead = self.catalog.iter().filter(|e| e.deleted).count();
        if dead == 0 {
            return;
        }
        if dead * 4 > self.catalog.len() {
            self.catalog.retain(|e| !e.deleted);
        } else if !self.purge_merged_ids.is_empty() {
            let before = self.catalog.len();
            self.catalog
                .retain(|e| !(e.deleted && self.purge_merged_ids.contains(&e.id)));
            if self.catalog.len() == before {
                return;
            }
        } else {
            return;
        }
        self.catalog.shrink_to_fit();
        self.index = build_id_index(&self.catalog);
        self.col = VecColumn::from_catalog(&self.catalog);
        self.recs = RecPages::from_catalog(&self.catalog);
        self.dirty_rows.clear();
        self.bm25.stats = None;
    }

    /// FMT-9b: the file keeps float vectors in its records.
    pub(super) fn float_vectors(&self) -> bool {
        self.is_v9() && self.header.flags & FLAG_FLOAT_VECTORS != 0
    }

    /// FMT-9b: quantize `v` into the column for catalog row `idx` (written
    /// by the next flush).
    pub(super) fn stage_vector(&mut self, idx: usize, v: &[f32]) {
        let (h, norm) = veccol::quantize(v);
        let d = self.dimensions;
        if self.col.resident {
            let rows = self.catalog.len();
            let new_scored = self.catalog.get(idx).is_some_and(scored_row)
                && !self.col.have.get(idx).copied().unwrap_or(false);
            let scored = self.col.scored_rows + usize::from(new_scored);
            let fits = scored * veccol::entry_len(d) <= self.vector_cache_budget;
            if fits {
                self.col.scored_rows = scored;
                if self.col.data.len() < rows * d {
                    self.col.data.resize(rows * d, 0);
                    self.col.norms.resize(rows, 0.0);
                    self.col.have.resize(rows, false);
                }
                self.col.data[idx * d..(idx + 1) * d].copy_from_slice(&h);
                self.col.norms[idx] = norm;
                self.col.have[idx] = true;
            } else {
                // Grown past the budget: page the column from now on.
                self.col.data = Vec::new();
                self.col.norms = Vec::new();
                self.col.have = Vec::new();
                self.col.resident = false;
            }
        }
        self.col.hot.insert(idx, (h, norm));
        self.col.pending.push(idx);
        self.touch(idx);
        if let Some(r) = self.catalog[idx].v9.as_mut() {
            r.vec_page = 0;
            r.vec_slot = 0;
            r.vec_gen = 0;
        }
    }

    /// v0.33.0: stage row `idx` to share the file's single sentinel vector
    /// slot on the next flush (0 vector bytes per additional vectorless row,
    /// while remaining 100% forward-compatible with v0.11..v0.32.x v9 readers).
    pub(super) fn stage_sentinel_vector(&mut self, idx: usize) {
        self.col.hot.remove(&idx);
        if idx < self.col.have.len() {
            self.col.have[idx] = false;
        }
        self.col.pending_sentinel.push(idx);
        self.touch(idx);
        if let Some(r) = self.catalog[idx].v9.as_mut() {
            r.vec_page = 0;
            r.vec_slot = 0;
            r.vec_gen = 0;
        }
    }

    /// FMT-9b: row `idx` no longer needs its column entry (`row` is the row
    /// as it was): drop a staged one, or take it off its page and free the
    /// page once nothing live is left on it.
    pub(super) fn kill_vector(&mut self, idx: usize, row: &CatalogEntry) {
        self.col.hot.remove(&idx);
        if idx < self.col.have.len() {
            self.col.have[idx] = false;
        }
        let Some(r) = row.v9 else { return };
        if r.vec_page == 0 {
            return;
        }
        let empty = match self.col.page_rows.get_mut(&r.vec_page) {
            Some(rows) => {
                rows.retain(|&i| i != idx);
                rows.is_empty()
            }
            None => false,
        };
        if empty {
            self.col.page_rows.remove(&r.vec_page);
            if self.col.sentinel_page.is_some_and(|(p, _)| p == r.vec_page) {
                self.col.sentinel_page = None;
            }
            self.release_pages(r.vec_page, 1);
        }
    }

    /// FMT-9b.2: row `idx` no longer needs its record (`row` is the row as
    /// it was): drop a waiting one, free a span, or take it off its packed
    /// page and free the page once nothing live is left on it.
    /// FMT-9f: the rerank depth for an ANN query: the caller's pin, else
    /// on v9 at least [`V9_RERANK_PER_HIT`] × `top_k`, else the index's
    /// own default (`None`).
    pub(super) fn rerank_for(&self, ann: &IvfPqIndex, req: &RecallRequest) -> Option<usize> {
        if req.n_rerank.is_some() || !self.is_v9() {
            return req.n_rerank;
        }
        let (_, auto) = ann.effective_defaults();
        Some(auto.max(V9_RERANK_PER_HIT.saturating_mul(req.top_k)))
    }

    /// FMT-9e: is a turn created at `created_at` past this handle's
    /// compression cutoff?
    pub(super) fn turn_is_cold(&self, created_at: i64) -> bool {
        self.turn_compress_after == 0
            || created_at <= memory::now_secs().saturating_sub(self.turn_compress_after)
    }

    /// FMT-9e: is row `idx` a live, unsettled v9 turn?
    pub(super) fn unsettled_turn(&self, idx: usize) -> bool {
        let e = &self.catalog[idx];
        !e.deleted
            && e.v9
                .is_some_and(|r| r.kind == ROW_KIND_TURN && r.flags & ROW_SETTLED == 0)
    }

    /// FMT-9e: settle row `idx`'s turn record, whose stored bytes are
    /// `bytes`: compress them if it pays, and mark the row settled.
    /// Returns the bytes to store (unchanged if not worth compressing);
    /// the caller writes them. Updates the row's length.
    pub(super) fn settle_turn(&mut self, idx: usize, bytes: Vec<u8>) -> Vec<u8> {
        let out = if bytes.starts_with(&ZSTD_MAGIC) {
            bytes
        } else {
            compress_turn_record(bytes)
        };
        let e = &mut self.catalog[idx];
        e.len = out.len() as u32;
        if let Some(r) = e.v9.as_mut() {
            r.flags |= ROW_SETTLED;
        }
        self.touch(idx);
        self.dirty_catalog = true;
        out
    }

    /// FMT-9e: compress up to [`COLD_TURNS_PER_COMMIT`] plain turns that
    /// have aged past the cutoff. Runs at the top of a flush that's
    /// already writing, before [`Mnemo::pack_records`], which packs the
    /// rewritten records.
    pub(super) fn settle_cold_turns(&mut self) -> Result<()> {
        if !self.is_v9() || !self.dirty_catalog {
            return Ok(());
        }
        let picked: Vec<usize> = (0..self.catalog.len())
            .filter(|&i| {
                self.unsettled_turn(i)
                    && self.catalog[i]
                        .v9
                        .is_some_and(|r| self.turn_is_cold(r.created_at))
            })
            .take(COLD_TURNS_PER_COMMIT)
            .collect();
        for idx in picked {
            let old = self.catalog[idx].clone();
            let bytes = self.read_record(&old)?;
            let before = bytes.len();
            let out = self.settle_turn(idx, bytes);
            if out.len() == before {
                continue;
            }
            self.kill_record(idx, &old);
            let gen = self.write_gen();
            let e = &mut self.catalog[idx];
            if out.len() + REC_SLOT_BYTES <= REC_PAGE_CAP {
                e.start_page = 0;
                e.page_count = 1;
                e.gen = gen;
                if let Some(r) = e.v9.as_mut() {
                    r.rec_slot = 0;
                }
                self.recs.hot.insert(idx, out);
                self.recs.pending.push(idx);
            } else {
                let (start, pc, gen) = self.write_record(&out)?;
                let e = &mut self.catalog[idx];
                e.start_page = start;
                e.page_count = pc;
                e.gen = gen;
                if let Some(r) = e.v9.as_mut() {
                    r.rec_slot = REC_SPAN;
                }
            }
        }
        Ok(())
    }

    pub(super) fn kill_record(&mut self, idx: usize, row: &CatalogEntry) {
        self.recs.hot.remove(&idx);
        let Some(r) = row.v9 else { return };
        if r.rec_slot == REC_SPAN {
            self.release_pages(row.start_page, row.page_count as u64);
            return;
        }
        if row.start_page == 0 {
            return;
        }
        let empty = match self.recs.page_rows.get_mut(&row.start_page) {
            Some(rows) => {
                rows.retain(|&i| i != idx);
                rows.is_empty()
            }
            None => false,
        };
        if empty {
            self.recs.page_rows.remove(&row.start_page);
            self.release_pages(row.start_page, 1);
        }
    }

    /// FMT-9b.2: pack the waiting records, plus the live records of up to
    /// [`VACUUM_PAGES_PER_COMMIT`] sparse pages (under 3/4 full), into
    /// fresh record pages, filling each before starting the next. Runs at
    /// the top of a flush, before the catalog is serialized (it moves rows'
    /// record locations), and only when something is waiting.
    pub(super) fn pack_records(&mut self) -> Result<()> {
        if !self.is_v9() || self.recs.pending.is_empty() {
            return Ok(());
        }
        let mut sparse: Vec<(u64, usize)> = self
            .recs
            .page_rows
            .iter()
            .filter(|(_, rows)| {
                let live: usize = rows
                    .iter()
                    .map(|&i| self.catalog[i].len as usize + REC_SLOT_BYTES)
                    .sum();
                live * 4 < REC_PAGE_CAP * 3
            })
            .map(|(&p, rows)| (p, rows.len()))
            .collect();
        sparse.sort_unstable();
        let sparse = vacuum_pick(sparse);
        let mut order: Vec<usize> = Vec::new();
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for p in sparse {
            let rows = self.recs.page_rows.remove(&p).unwrap_or_default();
            if let Some(&first) = rows.first() {
                let page = self.pager.read_page_uncached(p, self.catalog[first].gen)?;
                for idx in rows {
                    let slot = self.catalog[idx].v9.map_or(0, |r| r.rec_slot);
                    let mut b = record_slot(&page, slot)?;
                    // FMT-9e: a vacuum that moves a plain turn compresses it.
                    if self.unsettled_turn(idx) {
                        b = self.settle_turn(idx, b);
                    }
                    self.recs.hot.insert(idx, b);
                    if seen.insert(idx) {
                        order.push(idx);
                    }
                }
            }
            self.release_pages(p, 1);
        }
        let pending = std::mem::take(&mut self.recs.pending);
        for idx in pending {
            if self.recs.hot.contains_key(&idx) && seen.insert(idx) {
                order.push(idx);
            }
        }
        let gen = self.write_gen();
        let mut i = 0;
        while i < order.len() {
            let mut used = 0usize;
            let mut j = i;
            while j < order.len() {
                let l = self.recs.hot[&order[j]].len() + REC_SLOT_BYTES;
                if j > i && used + l > REC_PAGE_CAP {
                    break;
                }
                used += l;
                j += 1;
            }
            let page = self.alloc_pages(1);
            let bytes = {
                let recs: Vec<&[u8]> = order[i..j]
                    .iter()
                    .map(|k| self.recs.hot[k].as_slice())
                    .collect();
                encode_record_page(gen, &recs)
            };
            self.pager.write_page(page, gen, &bytes)?;
            for (slot, &k) in order[i..j].iter().enumerate() {
                self.touch(k);
                let e = &mut self.catalog[k];
                e.start_page = page;
                e.page_count = 1;
                e.gen = gen;
                if let Some(r) = e.v9.as_mut() {
                    r.rec_slot = slot as u16;
                }
            }
            self.recs.page_rows.insert(page, order[i..j].to_vec());
            i = j;
        }
        for k in order {
            self.recs.hot.remove(&k);
        }
        self.dirty_catalog = true;
        Ok(())
    }

    /// FMT-9b: row `e`'s column entry (fp16 values and norm), from the
    /// staged set, the resident column, or its page.
    /// Whether a row's vector waits in the hot set (not on a page yet).
    pub(super) fn has_hot_vector(&self, e: &CatalogEntry) -> bool {
        self.index
            .get(e.id, &self.catalog)
            .is_some_and(|idx| self.col.hot.contains_key(&idx))
    }

    /// FMT-9b / v0.33.0: row `e`'s column entry if it has a stored vector, or
    /// `None` for a vectorless v9 row (`vec_page == 0` and not staged in `hot`).
    pub(super) fn column_entry_opt(&mut self, e: &CatalogEntry) -> Result<Option<(Vec<u16>, f32)>> {
        let d = self.dimensions;
        if let Some(idx) = self.index.get(e.id, &self.catalog) {
            if let Some((h, n)) = self.col.hot.get(&idx) {
                return Ok(Some((h.clone(), *n)));
            }
            if self.col.resident && self.col.have.get(idx).copied().unwrap_or(false) {
                return Ok(Some((
                    self.col.data[idx * d..(idx + 1) * d].to_vec(),
                    self.col.norms[idx],
                )));
            }
        }
        let r =
            e.v9.ok_or_else(|| MnemoError::Invalid("v9 row without a vector entry".into()))?;
        if r.vec_page == 0 {
            return Ok(None);
        }
        let page = self.pager.read_page(r.vec_page, r.vec_gen)?;
        Ok(Some(veccol::decode_entry(&page, d, r.vec_slot as usize)?))
    }

    pub(super) fn column_entry(&mut self, e: &CatalogEntry) -> Result<(Vec<u16>, f32)> {
        self.column_entry_opt(e)?
            .ok_or_else(|| MnemoError::Invalid("vector entry not written yet".into()))
    }

    /// MOBILE-2d: the catalog rows recall scores ([`scored_row`]).
    pub(super) fn scored_rows(&self) -> usize {
        self.catalog.iter().filter(|e| scored_row(e)).count()
    }

    /// MOBILE-2d: how recall scores vectors on this handle right now.
    pub(super) fn recall_mode(&mut self) -> Result<RecallMode> {
        self.ensure_ann()?;
        if self.ann.is_some() {
            return Ok(RecallMode::Indexed);
        }
        if self.is_v9()
            && self.scored_rows() * veccol::entry_len(self.dimensions) <= self.vector_cache_budget
        {
            return Ok(RecallMode::ExactResident);
        }
        Ok(RecallMode::ExactPaged)
    }

    /// FMT-9b: make the column resident if it fits the budget: allocate it
    /// (zeroed, so untouched rows cost no memory) and copy in the staged
    /// entries. Rows fill a vector page at a time on first use
    /// ([`Mnemo::fill_column_page`]). A no-op once resident, and on v8.
    pub(super) fn ensure_column(&mut self) -> Result<()> {
        if !self.is_v9() || self.col.resident {
            return Ok(());
        }
        let d = self.dimensions;
        let rows = self.catalog.len();
        let scored = self.scored_rows();
        if scored * veccol::entry_len(d) > self.vector_cache_budget {
            return Ok(());
        }
        self.col.scored_rows = scored;
        // Allocated for every catalog row, zeroed: the OS maps the pages
        // lazily, and only scored rows are ever filled. v0200-3: with room
        // for an eighth more rows, mapped lazily too, so the rows that later
        // commits add (a shared handle's catch-ups, this handle's own
        // writes) grow it in place instead of copying it into a new block.
        let room = rows + rows / 8 + 64;
        self.col.data = vec![0u16; room * d];
        self.col.data.truncate(rows * d);
        self.col.norms = vec![0f32; rows];
        self.col.have = vec![false; rows];
        let hot: Vec<(usize, Vec<u16>, f32)> = self
            .col
            .hot
            .iter()
            .filter(|(&i, _)| i < rows)
            .map(|(&i, (h, n))| (i, h.clone(), *n))
            .collect();
        for (i, h, n) in hot {
            self.col.data[i * d..(i + 1) * d].copy_from_slice(&h);
            self.col.norms[i] = n;
            self.col.have[i] = true;
        }
        self.col.resident = true;
        Ok(())
    }

    /// FMT-9b: fill the resident column from row `idx`'s vector page: every
    /// live row on that page, in one decrypt that bypasses the page cache.
    pub(super) fn fill_column_page(&mut self, idx: usize) -> Result<()> {
        let Some(r) = self.catalog[idx].v9 else {
            return Ok(());
        };
        if r.vec_page == 0 {
            return Ok(());
        }
        let bytes = self.pager.read_page_uncached(r.vec_page, r.vec_gen)?;
        self.decode_column_page(r.vec_page, &bytes, &[idx])
    }

    /// PERF-2 (v0.19.0): fill the resident column for every scored row in
    /// `rows` that isn't filled yet, reading all their vector pages in one
    /// batch ([`Pager::read_pages_uncached`]: one read per run of adjacent
    /// pages, decrypted in parallel when there are enough). A no-op unless
    /// the column is resident; fewer than two pages go one at a time.
    pub(super) fn fill_column_rows(&mut self, rows: &[usize]) -> Result<()> {
        if !self.col.resident {
            return Ok(());
        }
        let mut pages: Vec<(u64, u64)> = Vec::new();
        let mut wanted: std::collections::HashMap<u64, Vec<usize>> =
            std::collections::HashMap::new();
        for &idx in rows {
            if idx >= self.col.have.len() || self.col.have[idx] || self.col.hot.contains_key(&idx) {
                continue;
            }
            let Some(r) = self.catalog[idx].v9 else {
                continue;
            };
            if r.vec_page == 0 || !scored_row(&self.catalog[idx]) {
                continue;
            }
            let rows_on_page = wanted.entry(r.vec_page).or_default();
            if rows_on_page.is_empty() {
                pages.push((r.vec_page, r.vec_gen));
            }
            rows_on_page.push(idx);
        }
        if pages.len() < 2 {
            return Ok(());
        }
        // Streamed (`Pager::for_each_page`): small buffers, decrypted on
        // threads started once for the fill, decoded here as they arrive.
        let d = self.dimensions;
        let (col, catalog) = (&mut self.col, &self.catalog);
        self.pager.for_each_page(&pages, |i, bytes| {
            let page = pages[i].0;
            let extra = wanted.remove(&page).unwrap_or_default();
            decode_into_column(col, catalog, d, page, bytes, &extra)
        })
    }

    /// FMT-9b: decode one vector page's live scored rows (and `extra`, the
    /// rows asked for) into the resident column.
    fn decode_column_page(&mut self, page: u64, bytes: &[u8], extra: &[usize]) -> Result<()> {
        decode_into_column(
            &mut self.col,
            &self.catalog,
            self.dimensions,
            page,
            bytes,
            extra,
        )
    }

    /// v0.33.0: inspect a candidate vector page on disk to verify it is a
    /// dedicated 1-entry sentinel page (`count == 1` and slot 0 is the exact
    /// quantized sentinel unit vector).
    fn is_dedicated_sentinel_page(&mut self, p: u64, g: u64) -> bool {
        if let Ok(page) = self.pager.read_page(p, g) {
            if page.len() >= veccol::PAGE_HEADER
                && page[0] == veccol::PAGE_KIND_VECTOR
                && u16::from_le_bytes([page[4], page[5]]) == 1
            {
                if let Ok((h, _)) = veccol::decode_entry(&page, self.dimensions, 0) {
                    return is_sentinel_fp16(&h);
                }
            }
        }
        false
    }

    /// v0.33.0: find this file's live shared 1-entry sentinel vector page, or
    /// allocate one once if none exists yet.
    fn resolve_or_alloc_sentinel_page(&mut self) -> Result<(u64, u64)> {
        if let Some((p, g)) = self.col.sentinel_page {
            // RB-035.1: validate that every row still mapped to `p` shares
            // slot 0 and the exact cached generation `g`.
            let valid = self.col.page_rows.get(&p).is_some_and(|rows| {
                !rows.is_empty()
                    && rows.iter().all(|&i| {
                        self.catalog[i]
                            .v9
                            .is_some_and(|r| r.vec_page == p && r.vec_slot == 0 && r.vec_gen == g)
                    })
            });
            if valid {
                return Ok((p, g));
            }
            self.col.sentinel_page = None;
        }
        // Discover an existing dedicated 1-entry sentinel page written before
        // reopen so vectorless writes across sessions never allocate extra pages.
        let mut candidates: Vec<(u64, u64)> = self
            .col
            .page_rows
            .iter()
            .filter_map(|(&p, rows)| {
                let first = *rows.first()?;
                let r0 = self.catalog[first].v9?;
                let all_slot0 = rows.iter().all(|&i| {
                    self.catalog[i].v9.is_some_and(|r| {
                        r.vec_page == p && r.vec_slot == 0 && r.vec_gen == r0.vec_gen
                    })
                });
                if all_slot0 && (rows.len() >= 2 || is_vectorless_row(r0.kind, false)) {
                    Some((p, r0.vec_gen))
                } else {
                    None
                }
            })
            .collect();
        candidates.sort_unstable();
        for (p, g) in candidates {
            if self.is_dedicated_sentinel_page(p, g) {
                self.col.sentinel_page = Some((p, g));
                return Ok((p, g));
            }
        }
        let page = self.alloc_pages(1);
        let gen = self.write_gen();
        let sentinel = self.sentinel_vector();
        let (h, norm) = veccol::quantize(&sentinel);
        let bytes = veccol::encode_page(self.dimensions, gen, &[(&h, norm)]);
        self.pager.write_page(page, gen, &bytes)?;
        self.col.sentinel_page = Some((page, gen));
        Ok((page, gen))
    }

    /// FMT-9b: write the staged column entries, plus the live entries of up
    /// to [`VACUUM_PAGES_PER_COMMIT`] sparse pages (under 3/4 full), into
    /// fresh vector pages. Runs at the top of a flush, before the catalog
    /// is serialized, since it moves rows' vector locations. Only when
    /// something is staged, so a flush with no new vectors writes none.
    pub(super) fn pack_vectors(&mut self) -> Result<()> {
        if !self.is_v9() || (self.col.pending.is_empty() && self.col.pending_sentinel.is_empty()) {
            return Ok(());
        }
        // 1. v0.33.0: assign all staged vectorless rows to the single shared
        // sentinel vector slot `(spage, 0, sgen)`.
        if !self.col.pending_sentinel.is_empty() {
            let pending_s = std::mem::take(&mut self.col.pending_sentinel);
            let mut seen_s = std::collections::HashSet::new();
            let sentinel_rows: Vec<usize> = pending_s
                .into_iter()
                .filter(|&idx| {
                    seen_s.insert(idx)
                        && !self.catalog[idx].deleted
                        && !self.col.hot.contains_key(&idx)
                        && self.catalog[idx].v9.is_some_and(|r| r.vec_page == 0)
                })
                .collect();
            if !sentinel_rows.is_empty() {
                let (spage, sgen) = self.resolve_or_alloc_sentinel_page()?;
                for idx in sentinel_rows {
                    self.touch(idx);
                    if let Some(r) = self.catalog[idx].v9.as_mut() {
                        r.vec_page = spage;
                        r.vec_slot = 0;
                        r.vec_gen = sgen;
                    }
                    self.col.page_rows.entry(spage).or_default().push(idx);
                }
                self.dirty_catalog = true;
            }
        }
        if self.col.pending.is_empty() {
            return Ok(());
        }
        let d = self.dimensions;
        let per = veccol::per_page(d);
        let sentinel_p = self.col.sentinel_page.map(|(p, _)| p);
        let mut sparse: Vec<(u64, usize)> = self
            .col
            .page_rows
            .iter()
            .filter(|(&p, rows)| {
                if sentinel_p == Some(p) {
                    return false;
                }
                // Never vacuum a multi-row shared sentinel page (multiple rows
                // pointing at slot 0) into per-row copies.
                let multi_slot0 = rows.len() >= 2
                    && rows
                        .iter()
                        .all(|&i| self.catalog[i].v9.is_some_and(|r| r.vec_slot == 0));
                if multi_slot0 {
                    return false;
                }
                rows.len() * 4 < per * 3
            })
            .map(|(&p, rows)| (p, rows.len()))
            .collect();
        sparse.sort_unstable();
        // RB-035.1: distinguish a dedicated 1-row sentinel page (e.g. before
        // `self.col.sentinel_page` has been cached on this handle) from a
        // normal 1-row embedded turn page by inspecting the on-disk page
        // header + fp16 entry instead of skipping by row kind alone.
        let mut vacuum_candidates: Vec<(u64, usize)> = Vec::with_capacity(sparse.len());
        for (p, n) in sparse {
            if n == 1 {
                if let Some(r0) = self
                    .col
                    .page_rows
                    .get(&p)
                    .and_then(|rows| rows.first())
                    .and_then(|&i| self.catalog[i].v9)
                {
                    if r0.vec_slot == 0
                        && is_vectorless_row(r0.kind, false)
                        && self.is_dedicated_sentinel_page(p, r0.vec_gen)
                    {
                        if self.col.sentinel_page.is_none() {
                            self.col.sentinel_page = Some((p, r0.vec_gen));
                        }
                        continue;
                    }
                }
            }
            vacuum_candidates.push((p, n));
        }
        let sparse = vacuum_pick(vacuum_candidates);
        let mut order: Vec<usize> = Vec::new();
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for p in sparse {
            let rows = self.col.page_rows.remove(&p).unwrap_or_default();
            for idx in rows {
                let e = self.catalog[idx].clone();
                let v = self.column_entry(&e)?;
                self.col.hot.insert(idx, v);
                if seen.insert(idx) {
                    order.push(idx);
                }
            }
            self.release_pages(p, 1);
        }
        let pending = std::mem::take(&mut self.col.pending);
        for idx in pending {
            if self.col.hot.contains_key(&idx) && seen.insert(idx) {
                order.push(idx);
            }
        }
        let gen = self.write_gen();
        for chunk in order.chunks(per) {
            let page = self.alloc_pages(1);
            let bytes = {
                let entries: Vec<(&[u16], f32)> = chunk
                    .iter()
                    .map(|i| {
                        let (h, n) = &self.col.hot[i];
                        (h.as_slice(), *n)
                    })
                    .collect();
                veccol::encode_page(d, gen, &entries)
            };
            self.pager.write_page(page, gen, &bytes)?;
            for (slot, &i) in chunk.iter().enumerate() {
                self.touch(i);
                if let Some(r) = self.catalog[i].v9.as_mut() {
                    r.vec_page = page;
                    r.vec_slot = slot as u16;
                    r.vec_gen = gen;
                }
            }
            self.col.page_rows.insert(page, chunk.to_vec());
        }
        for i in order {
            self.col.hot.remove(&i);
        }
        self.dirty_catalog = true;
        Ok(())
    }

    /// FMT-9: before this session seals its first v9 page, commit a
    /// header-only transaction that bumps `wal_seq`.
    ///
    /// A page's generation is the id of the transaction that writes it,
    /// and that id is `wal_seq + 1`, which is only made durable by the
    /// commit. If a session crashes before committing, its pages (orphan
    /// data pages, or uncommitted WAL frames) carry an id the next session
    /// would hand out again, for the same pages (allocation is
    /// deterministic). An attacker holding a copy of the crashed file could
    /// then swap an orphan back in under a matching generation. Burning
    /// one id durably per writable session rules that out: every id this
    /// session uses is above every id any earlier session used. Costs one
    /// small commit per session, on its first write only.
    pub(super) fn ensure_gen_lease(&mut self) -> Result<()> {
        if !self.is_v9() || self.gen_leased || self.read_only {
            return Ok(());
        }
        self.header.wal_seq += 1;
        let wal_start = self.header.wal_start;
        self.relocate_header_through_wal(wal_start)?;
        self.gen_leased = true;
        Ok(())
    }

    /// Write a serialized record (memory or cache entry) to fresh pages.
    /// Returns `(start_page, page_count, generation)`.
    pub(super) fn write_record(&mut self, bytes: &[u8]) -> Result<(u64, u32, u64)> {
        self.ensure_gen_lease()?;
        let pc = bytes.len().div_ceil(PAYLOAD).max(1);
        let start = self.alloc_pages(pc as u64);
        let gen = self.write_gen();
        for i in 0..pc {
            let lo = i * PAYLOAD;
            let hi = ((i + 1) * PAYLOAD).min(bytes.len());
            self.pager
                .write_page(start + i as u64, gen, &bytes[lo..hi])?;
        }
        Ok((start, pc as u32, gen))
    }

    /// Read a record run of `pages` pages at `start`, sealed under `gen`.
    pub(super) fn read_record_run(
        &mut self,
        start: u64,
        pages: u32,
        len: u32,
        gen: u64,
    ) -> Result<Vec<u8>> {
        let mut buf = Vec::with_capacity(len as usize);
        for i in 0..pages as u64 {
            buf.extend_from_slice(&self.pager.read_page(start + i, gen)?);
        }
        buf.truncate(len as usize);
        Ok(buf)
    }

    pub(super) fn read_record(&mut self, e: &CatalogEntry) -> Result<Vec<u8>> {
        // FMT-9b.2: a packed v9 record is one slot of a shared page, or
        // still waiting for the next flush.
        if let Some(r) = e.v9 {
            if r.rec_slot != REC_SPAN {
                if e.start_page == 0 {
                    return self
                        .index
                        .get(e.id, &self.catalog)
                        .and_then(|idx| self.recs.hot.get(&idx).cloned())
                        .ok_or_else(|| MnemoError::Invalid("record not written yet".into()));
                }
                let page = self.pager.read_page(e.start_page, e.gen)?;
                return record_slot(&page, r.rec_slot);
            }
        }
        let mut buf = Vec::with_capacity(e.len as usize);
        for i in 0..e.page_count as u64 {
            buf.extend_from_slice(&self.pager.read_page(e.start_page + i, e.gen)?);
        }
        buf.truncate(e.len as usize);
        Ok(buf)
    }

    /// Decode a stored memory record body. FMT-9e: on v9 it may be a zstd
    /// frame (a compressed turn); v8 records are always plain.
    pub(super) fn decode_memory(&self, bytes: &[u8]) -> Result<Memory> {
        let plain = if self.is_v9() {
            plain_record(bytes)?
        } else {
            std::borrow::Cow::Borrowed(bytes)
        };
        rmp_serde::from_slice(&plain).map_err(|err| MnemoError::Serialize(err.to_string()))
    }

    pub(super) fn read_memory(&mut self, e: &CatalogEntry) -> Result<Memory> {
        let m = self.read_memory_meta(e)?;
        self.finish_memory(e, m)
    }

    /// Complete a record decoded by [`Mnemo::read_memory_meta`]: its
    /// vector and the catalog's live access stats.
    pub(super) fn finish_memory(&mut self, e: &CatalogEntry, mut m: Memory) -> Result<Memory> {
        // FMT-9b: a v9 record carries no vector (unless the file keeps
        // float vectors); it comes from the column, fp16-rounded, or falls
        // back to the sentinel unit vector for vectorless rows (v0.33.0).
        if e.v9.is_some() && !self.float_vectors() {
            m.vector = match self.column_entry_opt(e)? {
                Some((h, _)) => veccol::dequantize(&h),
                None => self.sentinel_vector(),
            };
        }
        // The catalog is the source of truth for access stats — the values
        // in the record body are a stale snapshot from when the record was
        // last written. Overwrite them here so consumers always see live
        // values regardless of when the record was last serialized.
        m.accessed_at = e.accessed_at;
        m.access_count = e.access_count;
        Ok(m)
    }

    /// Serialize and store a memory (insert or overwrite by ID).
    pub(super) fn put(&mut self, m: Memory) -> Result<Ulid> {
        self.put_checked(m, true, true, true, false)
    }

    /// [`Mnemo::put`] for a record already in a file: the compaction copy
    /// (and so the rekeyed exports and the import). It keeps the dimension
    /// check but skips the zero-vector check, which is a write-time rule:
    /// a file written before that rule can hold an all-zero vector, and
    /// compaction must still carry it. Preserves `m.metadata` verbatim
    /// without stamping `_mnemo.author` or `_mnemo.hlc` (`RB-022.1`).
    pub(super) fn put_existing(&mut self, m: Memory) -> Result<Ulid> {
        self.put_checked(m, false, false, false, false)
    }

    /// [`Mnemo::put_existing`] while forcing the row to be stored without a
    /// vector column entry (`vec_page == 0`, used by compaction when dropping
    /// turn vectors or preserving already-vectorless rows).
    pub(super) fn put_existing_vectorless(&mut self, m: Memory) -> Result<Ulid> {
        self.put_checked(m, false, false, false, true)
    }

    /// v0.21.0 (13.7): the next clock stamp: now in unix milliseconds, or
    /// past the largest stamp this handle has seen, or past `prev` (the
    /// record's own earlier stamp), whichever is largest.
    ///
    /// A stamp more than [`HLC_AHEAD_NOTICE_MS`] ahead of the clock (a copy
    /// written on a computer whose clock ran ahead) is still gone past, and
    /// the handle says so once in its [`Mnemo::notices`].
    pub(super) fn next_hlc(&mut self, prev: u64) -> u64 {
        let now = self.hlc_now_ms();
        let seen = self.hlc_last.max(prev);
        if seen > now.saturating_add(HLC_AHEAD_NOTICE_MS) && !self.hlc_clock.ahead_noted {
            self.hlc_clock.ahead_noted = true;
            self.notices.push(clock_ahead_notice(seen - now));
        }
        let hlc = now
            .max(self.hlc_last.saturating_add(1))
            .max(prev.saturating_add(1));
        self.hlc_last = hlc;
        self.hlc_clock.first.get_or_insert(hlc);
        hlc
    }

    /// v0.21.0 (13.7): the clock stamps are taken from, in unix ms: the
    /// wall clock, or in a dev-hooks build a frozen one, plus the tests'
    /// offset (RB-019.8).
    pub(super) fn hlc_now_ms(&self) -> u64 {
        let wall = self.hlc_clock.frozen_ms.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64)
        });
        #[cfg(feature = "dev-hooks")]
        let env: i64 = std::env::var("MNEMO_DEV_HLC_OFFSET_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        #[cfg(not(feature = "dev-hooks"))]
        let env: i64 = 0;
        let offset = self.hlc_clock.offset_ms.saturating_add(env);
        if offset < 0 {
            wall.saturating_sub(offset.unsigned_abs())
        } else {
            wall.saturating_add(offset as u64)
        }
    }

    /// `stamp`: a write from this build (not a copy of a record already in
    /// a file), so it gets a fresh `_mnemo.hlc`.
    /// `stamp_author`: stamp `self.author` on newly inserted records (`true`
    /// on `put`, `false` on `put_existing` so imported/copied records keep
    /// their metadata verbatim; `RB-022.1`).
    fn put_checked(
        &mut self,
        mut m: Memory,
        refuse_zero: bool,
        stamp: bool,
        stamp_author: bool,
        force_vectorless: bool,
    ) -> Result<Ulid> {
        let do_stamp = stamp && !self.hlc_clock.older_build;
        if m.vector.len() != self.dimensions {
            return Err(MnemoError::DimensionMismatch {
                expected: self.dimensions,
                got: m.vector.len(),
            });
        }
        // Reject all-zero vectors (Phase 3 PR 10a; breaking vs 0.4.x).
        // A zero vector scores exactly 0.0 on every cosine query — it
        // can't contribute signal, but recency / importance can still
        // pull it into top-k as noise. We'd rather fail loudly at
        // `remember` than let a mis-embedded entry pollute recall
        // quality for the life of the database. Scaffold manifests now
        // use a sentinel unit vector so this check doesn't trip them.
        if refuse_zero && embed::is_zero_vector(&m.vector) {
            return Err(MnemoError::Invalid(
                "all-zero vector refused: it scores 0.0 on every cosine query and \
                 pollutes recall; check your embedder returned a real embedding"
                    .into(),
            ));
        }
        let v9 = self.is_v9();
        let row_kind = row_tags(&m).kind;
        // RB-035.2: decide vectorless storage BEFORE stamping `_mnemo.ver`, and
        // normalize `m.vector` to the sentinel unit vector so `version_hash(&m)`
        // matches what `finish_memory` reconstructs on read. On `put_existing`
        // (`!stamp && !force_vectorless`), preserve any real non-sentinel vector
        // carried by an older-build peer record so its stamped `_mnemo.ver`
        // stays consistent across sync/merge.
        let skip_vector = v9
            && !self.float_vectors()
            && (force_vectorless
                || (stamp && is_vectorless_row(row_kind, self.embed_turns))
                || (!stamp && is_vectorless_row(row_kind, false) && is_sentinel_f32(&m.vector)));
        if skip_vector {
            m.vector = self.sentinel_vector();
        }
        if m.id == Ulid::nil() {
            m.id = Ulid::new();
        }
        let id_u: u128 = m.id.0;
        // 13a: a new record (an id the catalog doesn't hold live) carries
        // its handle's author; an overwrite in place keeps its own. Before the
        // version's hash, so `_mnemo.ver` is the hash of what is stored.
        // RB-022.1: skip on `put_existing` so imported peer records, pristine
        // conflict copies, and materialized `older_delete_id` tombstones are
        // never mutated to carry the importer's `_mnemo.author`.
        if stamp_author {
            if let Some(a) = &self.author {
                let live = self
                    .index
                    .get(id_u, &self.catalog)
                    .is_some_and(|i| !self.catalog[i].deleted);
                if !live {
                    m.metadata
                        .entry(MNEMO_META_AUTHOR.to_string())
                        .or_insert_with(|| Value::String(a.clone()));
                }
            }
        }
        if do_stamp {
            let prev = m
                .metadata
                .get(MNEMO_META_HLC)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            // Never before the write's own `_mnemo.updated_at`, so a
            // record's number (the larger of the two) is its stamp and a
            // later version's is always larger. The wall clock gives that
            // already; a test's frozen clock might not.
            let updated_ms = m
                .metadata
                .get(crate::memory::MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .map_or(0, |s| s.max(0) as u64 * 1000);
            let hlc = self.next_hlc(prev.max(updated_ms.saturating_sub(1)));
            m.metadata
                .insert(MNEMO_META_HLC.to_string(), Value::from(hlc));
            // decision.v0210-ancestry: an in-place rewrite (the record
            // carries the version it was read as) keeps that version among
            // the ones before, so a merge can tell this one descends from
            // it; then this version's own hash.
            let old_ver = m.metadata.get(MNEMO_META_VER).and_then(Value::as_u64);
            let live = self
                .index
                .get(id_u, &self.catalog)
                .filter(|&i| !self.catalog[i].deleted);
            if let (true, Some(v)) = (prev > 0, old_ver) {
                let mut before = hlc_prev(&m);
                before.insert((prev, v));
                set_hlc_prev(&mut m, before);
            } else if let Some(i) = live {
                // RB-020.1 (3), RB-020.5: this build's first rewrite of a
                // record an older build wrote (no version hash). The
                // stored record (one decrypt) is listed among the earlier
                // versions as a merge sees an unstamped one, so the edit
                // descends from the copy that wasn't edited; and it's
                // given the first stamp an older build never wrote, from
                // when it was created (its id's millisecond), so its place
                // in its key's chain
                // doesn't move when it's superseded.
                let entry = self.catalog[i].clone();
                let old = self.read_memory(&entry)?;
                let mut before = hlc_prev(&m);
                before.insert(super::merge::own_pair(&old));
                set_hlc_prev(&mut m, before);
                let first = old
                    .metadata
                    .get(crate::memory::MNEMO_META_FIRST_HLC)
                    .cloned()
                    .unwrap_or_else(|| Value::from((old.id.0 >> 80) as u64));
                m.metadata
                    .entry(crate::memory::MNEMO_META_FIRST_HLC.to_string())
                    .or_insert(first);
            }
            // A new write is one version, not the merge's combination.
            m.metadata.remove(crate::memory::MNEMO_META_MERGE_HEADS);
            m.metadata
                .remove(crate::memory::MNEMO_META_MERGE_STATUS_CONFLICT);
            m.metadata
                .remove(crate::memory::MNEMO_META_MERGE_STATUS_HEADS);
            // REV-019.1, RB-020.4: so an essence item's, a task's or a
            // finding's flag, which follows the versions it combines, is
            // settled by it at once, unless a merge's rename of it stands.
            let follows_heads = matches!(
                m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str),
                Some(
                    crate::memory::MNEMO_META_KIND_ESSENCE
                        | crate::memory::MNEMO_META_KIND_TASK
                        | crate::memory::MNEMO_META_KIND_FINDING
                )
            );
            if follows_heads
                && !m
                    .metadata
                    .contains_key(crate::memory::MNEMO_META_MERGE_NAME)
            {
                m.metadata.remove(crate::memory::MNEMO_META_MERGE_CONFLICT);
            }
            // REV-019.1: a write to a fact a merge flagged (the record, a
            // conflict copy, a key's version) settles it at once. A key's
            // version is marked settled too: its flag comes from the key's
            // chain, which a merge computes again, and a settled version
            // counts there as one a write follows.
            if !m.metadata.contains_key(MNEMO_META_KIND)
                && m.metadata
                    .remove(crate::memory::MNEMO_META_MERGE_CONFLICT)
                    .is_some()
                && m.metadata.contains_key(crate::memory::MNEMO_META_KEY)
            {
                m.metadata.insert(
                    crate::memory::MNEMO_META_MERGE_SETTLED.into(),
                    Value::Bool(true),
                );
            }
            // A new record's links are its own write's
            // (decision.v0210-chain-rule). A rewrite in place keeps the mark,
            // since the link it marks is unchanged.
            let live = self
                .index
                .get(id_u, &self.catalog)
                .is_some_and(|i| !self.catalog[i].deleted);
            if !live {
                m.metadata.remove(crate::memory::MNEMO_META_MERGE_LINKED);
                m.metadata
                    .entry(crate::memory::MNEMO_META_FIRST_HLC.to_string())
                    .or_insert_with(|| Value::from(hlc));
            }
            let ver = version_hash(&m);
            m.metadata
                .insert(MNEMO_META_VER.to_string(), Value::from(ver));
        }
        // R-004.2: an overwrite with the handle caches built reads the
        // stored version first (one decrypt), so the caches drop exactly
        // what it contributed.
        if self.layers.is_some() {
            if let Some(idx) = self.index.get(id_u, &self.catalog) {
                let old_entry = self.catalog[idx].clone();
                if !old_entry.deleted {
                    let old = self.read_memory(&old_entry)?;
                    self.note_removed(&old)?;
                }
            }
        }
        // FMT-9b: a v9 record is stored without its vector (unless the file
        // keeps float vectors); the vector goes to the fp16 column.
        let bytes = if v9 && !self.float_vectors() {
            let vector = std::mem::take(&mut m.vector);
            let b = rmp_serde::to_vec(&m);
            m.vector = vector;
            b
        } else {
            rmp_serde::to_vec(&m)
        }
        .map_err(|e| MnemoError::Serialize(e.to_string()))?;
        // FMT-9e / v0.33.0: compress v9 turns (once past `turn_compress_after`,
        // default 0 = at write time) and facts/other records >= 256 B using
        // strictly per-record isolated zstd-3 frames. The catalog's `len` is
        // the stored length, so packing and vacuum move the frame as is.
        let is_turn = v9 && meta_str(&m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_TURN);
        let settle =
            is_turn && (bytes.len() < TURN_ZSTD_MIN_BYTES || self.turn_is_cold(m.created_at));
        let bytes = if v9 && (!is_turn || settle) {
            compress_record_body(bytes)
        } else {
            bytes
        };
        // FMT-9b.2: a v9 record that fits a packed page waits for the next
        // flush, which packs it with others; a bigger one owns a run of
        // whole pages, written now as on v8.
        let packed = v9 && bytes.len() + REC_SLOT_BYTES <= REC_PAGE_CAP;
        // A waiting record has `start_page` 0. Its generation is never 0 on
        // v9: the row encoding leaves out a zero `gen`, which would shift
        // the `v9` field into its place (a deleted row can stay unpacked).
        let (start, pc, gen) = if packed {
            self.ensure_gen_lease()?;
            (0, 1, self.write_gen())
        } else {
            self.write_record(&bytes)?
        };
        let rec_len = bytes.len();
        // FMT-9d: a keyword-indexed v9 row gets a new BM25 document.
        let mut tags = v9.then(|| row_tags(&m));
        if let Some(r) = tags.as_mut() {
            if bm25_kind(r.kind) {
                // TOK-1: the file's tokenizer, so the index stays one kind.
                let tok = self.bm25_tokenizer()?;
                let (terms, len) = text::term_freqs(tok, &m.content);
                let as_segment = match tok {
                    text::Tokenizer::V1 => text::SegmentTokens::V1,
                    text::Tokenizer::V2 => text::SegmentTokens::V2,
                };
                self.bm25.pending_tokens = text::SegmentTokens::combine(
                    self.bm25.pending_tokens.into_iter().chain([as_segment]),
                );
                r.doc = self.bm25.manifest.next_doc;
                r.doc_len = len;
                self.bm25.manifest.next_doc += 1;
                self.bm25.pending.push((r.doc, terms));
            }
        }
        // FMT-9f: keep the BM25 stats current (below, once the row is
        // placed) instead of rescanning every row at the next commit.
        let bm25_new = tags.filter(|r| r.doc != 0 && bm25_kind(r.kind));
        // For overwrites preserve the existing access stats; for inserts
        // seed them from the memory (which carries them in its body).
        let (prev_accessed, prev_count) = match self.index.get(id_u, &self.catalog) {
            Some(idx) => (
                self.catalog[idx].accessed_at,
                self.catalog[idx].access_count,
            ),
            None => (m.accessed_at, m.access_count),
        };
        let entry = CatalogEntry {
            id: id_u,
            start_page: start,
            page_count: pc,
            len: rec_len as u32,
            deleted: false,
            accessed_at: prev_accessed,
            access_count: prev_count,
            gen,
            v9: tags.map(|mut r| {
                r.rec_slot = if packed { 0 } else { REC_SPAN };
                if settle {
                    r.flags |= ROW_SETTLED;
                }
                r
            }),
        };
        match self.index.get(id_u, &self.catalog) {
            Some(idx) => {
                // FMT-9 (a): the overwritten version's pages are freed by
                // this transaction's commit. A tombstone's pages were
                // already freed when its delete committed.
                if !self.catalog[idx].deleted {
                    let old = self.catalog[idx].clone();
                    if v9 {
                        self.kill_vector(idx, &old);
                        self.kill_record(idx, &old);
                    } else {
                        self.release_pages(old.start_page, old.page_count as u64);
                    }
                }
                if let (Some(stats), Some(old)) = (self.bm25.stats.as_mut(), self.catalog[idx].v9) {
                    if !self.catalog[idx].deleted && old.doc != 0 {
                        stats.remove(old.doc);
                    }
                }
                self.catalog[idx] = entry;
                self.touch(idx);
            }
            None => {
                self.index.insert(id_u, self.catalog.len(), &self.catalog);
                self.touch(self.catalog.len());
                self.catalog.push(entry);
            }
        }
        if let (Some(stats), Some(r)) = (self.bm25.stats.as_mut(), bm25_new) {
            if let Some(idx) = self.index.get(id_u, &self.catalog) {
                stats.insert(r.doc, idx, r.doc_len);
            }
        }
        self.dirty_catalog = true;
        if v9 {
            if let Some(idx) = self.index.get(id_u, &self.catalog) {
                if skip_vector {
                    self.stage_sentinel_vector(idx);
                } else {
                    self.stage_vector(idx, &m.vector);
                }
                if packed {
                    self.recs.hot.insert(idx, bytes);
                    self.recs.pending.push(idx);
                }
            }
        }

        // Keep the ANN index complete: assign the (new or changed) vector to
        // its nearest partition. Centroids/codebook stay fixed until rebuild.
        // R-004.2: only facts go in; turns, essence items and thread links
        // are read by kind and scope.
        if let Some(ann) = &mut self.ann {
            if is_ann_kind(&m) {
                ann.add(id_u, &m.vector);
                self.dirty_index = true;
                self.index_persist.changes += 1;
            } else if ann.contains(id_u) {
                ann.remove(id_u);
                self.dirty_index = true;
                self.index_persist.changes += 1;
            }
        }
        self.note_added(&m)?;

        // FIX-1 R-001.8 part 2: keep the lazy agent set in sync. If
        // it hasn't been built yet (no `stats()` call this session),
        // skip — the first `stats()` will build it from scratch. If
        // it has, add this memory's agent_id. An overwrite with the
        // same id and same agent is a no-op (BTreeSet::insert returns
        // false); an overwrite with a *changed* agent_id adds the new
        // agent but doesn't drop the old (we can't tell without a
        // decrypt whether the old agent still has live memories).
        // That's conservative in the right direction — `stats()` may
        // over-report by one agent until the next delete invalidates.
        if let Some(set) = &mut self.agent_set {
            set.insert(m.agent_id.clone());
        }
        Ok(m.id)
    }

    // --- public CRUD ------------------------------------------------------
}

/// FMT-9b: decode one vector page's live scored rows (and `extra`, the
/// rows asked for) into the resident column. A free function, so a caller
/// can fill the column while the pager is borrowed (PERF-2).
fn decode_into_column(
    col: &mut VecColumn,
    catalog: &[CatalogEntry],
    d: usize,
    page: u64,
    bytes: &[u8],
    extra: &[usize],
) -> Result<()> {
    let rows = col.page_rows.get(&page).cloned().unwrap_or_default();
    for i in rows.into_iter().chain(extra.iter().copied()) {
        if i >= col.have.len() || col.have[i] {
            continue;
        }
        // MOBILE-2d: a page also holds turns and essence items; recall
        // never reads them from the column, so they stay unfilled (a
        // row asked for is filled whatever it is).
        if !extra.contains(&i) && !scored_row(&catalog[i]) {
            continue;
        }
        let Some(ri) = catalog[i].v9 else {
            continue;
        };
        if ri.vec_page != page {
            continue;
        }
        let n = veccol::decode_entry_into(
            bytes,
            d,
            ri.vec_slot as usize,
            &mut col.data[i * d..(i + 1) * d],
        )?;
        col.norms[i] = n;
        col.have[i] = true;
    }
    Ok(())
}

/// v0.21.0 (decision.v0210-ancestry): a record's earlier versions, as
/// `(stamp, version)`.
pub(super) fn hlc_prev(m: &Memory) -> std::collections::BTreeSet<(u64, u64)> {
    m.metadata
        .get(MNEMO_META_HLC_PREV)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    Some((p.first()?.as_u64()?, p.get(1)?.as_u64()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Keep the [`HLC_PREV_KEEP`] largest of `before` as `_mnemo.hlc_prev`
/// (none: the key goes).
pub(super) fn set_hlc_prev(m: &mut Memory, before: std::collections::BTreeSet<(u64, u64)>) {
    let keep: Vec<Value> = before
        .into_iter()
        .rev()
        .take(HLC_PREV_KEEP)
        .map(|(s, v)| Value::Array(vec![Value::from(s), Value::from(v)]))
        .collect();
    if keep.is_empty() {
        m.metadata.remove(MNEMO_META_HLC_PREV);
    } else {
        m.metadata
            .insert(MNEMO_META_HLC_PREV.to_string(), Value::Array(keep));
    }
}

/// A version's hash: the record as written (its stamp included), less its
/// list of earlier versions, its own hash and its access stats, with the
/// vector after fp16 rounding. 62 bits: it stays an exact JSON integer, and
/// bit 62 is left for a merge's own versions ([`VER_MERGED`]).
pub(super) fn version_hash(m: &Memory) -> u64 {
    use sha2::{Digest, Sha256};
    let mut c = m.clone();
    c.metadata.remove(MNEMO_META_HLC_PREV);
    c.metadata.remove(MNEMO_META_VER);
    c.vector = crate::veccol::dequantize(&crate::veccol::quantize(&c.vector).0);
    c.accessed_at = 0;
    c.access_count = 0;
    let bytes = rmp_serde::to_vec(&c).unwrap_or_default();
    let d = Sha256::digest(&bytes);
    u64::from_be_bytes(d[..8].try_into().expect("8 bytes")) >> 2
}

/// v0.21.0: set on the hash of a version a merge made (neither input's).
/// A merge never lists such a version as an earlier one, so the lists name
/// only real writes, whatever order copies are merged in.
pub(super) const VER_MERGED: u64 = 1 << 62;

/// v0.21.0 (13.7): the notice for a stamp `lead_ms` ahead of the clock.
pub(super) fn clock_ahead_notice(lead_ms: u64) -> String {
    let hours = lead_ms / 3_600_000;
    let lead = if hours >= 48 {
        format!("{} days", hours / 24)
    } else {
        format!("{hours} hours")
    };
    format!(
        "a record in this file is stamped {lead} ahead of this computer's clock (it was \
         written where the clock ran ahead); new writes are stamped after it, so a merge \
         takes them as newer"
    )
}

#[cfg(test)]
mod row_flag_tests {
    use super::*;
    use crate::memory::VisibilitySet;

    /// RB-013.3: every row flag is a bit of its own.
    #[test]
    fn the_flags_are_distinct_bits() {
        let all = [
            ROW_SUPERSEDED,
            ROW_HAS_TTL,
            ROW_SHARED,
            ROW_SETTLED,
            ROW_PUBLIC,
            ROW_REVIEW,
            ROW_PRIVATE,
        ];
        for (i, a) in all.iter().enumerate() {
            assert_eq!(a.count_ones(), 1, "{a}");
            for b in &all[i + 1..] {
                assert_eq!(a & b, 0, "{a} and {b} share a bit");
            }
        }
    }

    /// RB-013.3: a settled turn isn't private, and neither is a fact whose
    /// row has the settled bit.
    #[test]
    fn a_settled_turn_is_not_private() {
        let d = VisibilitySet::DEFAULT;
        let only_private = VisibilitySet::parse(&["private"]).unwrap();
        assert!(row_visible(ROW_KIND_TURN, ROW_SETTLED, d));
        assert!(!row_visible(ROW_KIND_TURN, ROW_SETTLED, only_private));
        assert!(row_visible(ROW_KIND_TURN, ROW_SETTLED | ROW_PRIVATE, d));
        assert!(row_visible(ROW_KIND_FACT, ROW_SETTLED, d));
        assert!(!row_visible(ROW_KIND_FACT, ROW_PRIVATE, d));
        assert!(row_visible(ROW_KIND_FACT, ROW_PRIVATE, only_private));
    }

    #[test]
    fn compress_record_body_falls_back_on_incompressible_and_short_payloads() {
        // Shorter than TURN_ZSTD_MIN_BYTES (256 B) stays plain.
        let short = vec![b'a'; 200];
        let out_short = compress_record_body(short.clone());
        assert_eq!(out_short, short);
        assert!(!out_short.starts_with(&ZSTD_MAGIC));

        // High-entropy 512 B payload where zstd cannot shrink falls back to plain.
        let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut rand_bytes = Vec::with_capacity(512);
        for _ in 0..512 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            rand_bytes.push((s >> 24) as u8);
        }
        let out_rand = compress_record_body(rand_bytes.clone());
        assert_eq!(out_rand, rand_bytes);
        assert!(!out_rand.starts_with(&ZSTD_MAGIC));

        // Compressible >= 256 B payload compresses and round-trips through plain_record.
        let comp_in =
            b"the agent decided to ship v0.33.0 zero-format-bump v9 compression. ".repeat(12);
        let comp_out = compress_record_body(comp_in.clone());
        assert!(comp_out.starts_with(&ZSTD_MAGIC));
        assert!(comp_out.len() < comp_in.len());
        assert_eq!(
            plain_record(&comp_out).unwrap().as_ref(),
            comp_in.as_slice()
        );
    }

    /// RB-035.2: every v9 vectorless write (including caller-supplied vectors on
    /// essence items and `compact --drop-turn-vectors`) must stamp `_mnemo.ver`
    /// equal to `version_hash(&got)` after read-back reconstruction.
    #[test]
    fn rb035_2_vectorless_version_hash_matches_readback() {
        use crate::memory::{EssenceScope, EssenceSection, ThreadTurn, MNEMO_META_VER};
        use crate::store::{CompactOptions, KdfParams, Mnemo, MnemoConfig, TaskSpec};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ver_hash.mnemo");
        let cfg = MnemoConfig {
            dimensions: 16,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, "pw", cfg).unwrap();

        let mut non_sentinel = vec![0.0f32; 16];
        non_sentinel[3] = 1.0;

        // 1. Essence written with an explicit non-sentinel vector.
        let ess_id = db
            .essence_add_with_vector(
                EssenceScope::Project,
                EssenceSection::Decisions,
                "RB-035.2 hash check on essence",
                None,
                non_sentinel.clone(),
            )
            .unwrap();
        // 2. Task (vectorless coordination row).
        let (task, _) = db.task_add(&TaskSpec::new("RB-035.2 task hash")).unwrap();
        let task_id = task.id;
        // 3. Embedded turn (real vector) + vectorless turn (`embed_turns = false`).
        db.ingest_thread_with_vectors(
            "th-embed",
            &[ThreadTurn {
                turn_id: "t0".into(),
                role: "user".into(),
                content: "embedded turn before drop".into(),
                timestamp: Some(1_700_000_000),
            }],
            &[non_sentinel.clone()],
        )
        .unwrap();
        db.set_embed_turns(false);
        db.ingest_thread(
            "th-bm25",
            &[ThreadTurn {
                turn_id: "b0".into(),
                role: "user".into(),
                content: "bm25-only turn written vectorless".into(),
                timestamp: Some(1_700_000_010),
            }],
        )
        .unwrap();
        db.flush().unwrap();

        for id in [ess_id, task_id] {
            let got = db.get(&id).unwrap();
            let stamped = got
                .metadata
                .get(MNEMO_META_VER)
                .and_then(Value::as_u64)
                .expect("_mnemo.ver stamped");
            assert_eq!(
                version_hash(&got),
                stamped,
                "stamped _mnemo.ver must match reconstructed read-back for {id}"
            );
        }
        for m in db.thread_export("th-bm25").unwrap() {
            let stamped = m
                .metadata
                .get(MNEMO_META_VER)
                .and_then(Value::as_u64)
                .expect("_mnemo.ver stamped");
            assert_eq!(version_hash(&m), stamped);
        }
        let pre_drop = db.thread_export("th-embed").unwrap().pop().unwrap();
        let pre_pair = super::super::merge::own_pair(&pre_drop);
        db.close().unwrap();

        // 4. `compact --drop-turn-vectors` drops the embedded turn's vector,
        // stamps a strictly newer HLC + matching `_mnemo.ver`, and records
        // `pre_pair` in `_mnemo.hlc_prev`.
        let rep = Mnemo::compact_file_with_options(
            path.to_str().unwrap(),
            "pw",
            CompactOptions::default().drop_turn_vectors(true),
        )
        .unwrap();
        assert_eq!(rep.dropped_turn_vectors, 1);

        let mut db = Mnemo::open(&path, "pw").unwrap();
        let post_drop = db.thread_export("th-embed").unwrap().pop().unwrap();
        assert!(is_sentinel_f32(&post_drop.vector));
        let post_ver = post_drop
            .metadata
            .get(MNEMO_META_VER)
            .and_then(Value::as_u64)
            .expect("_mnemo.ver stamped");
        assert_eq!(version_hash(&post_drop), post_ver);
        assert_eq!(post_ver & VER_MERGED, 0);
        let post_hlc = post_drop
            .metadata
            .get(MNEMO_META_HLC)
            .and_then(Value::as_u64)
            .expect("_mnemo.hlc stamped");
        assert!(post_hlc > pre_pair.0);
        assert!(
            hlc_prev(&post_drop).contains(&pre_pair),
            "vector-dropped turn must causally descend from pre-drop version"
        );
    }

    /// RB-035.1: both `kill_vector` and `stage_sentinel_vector` must clear
    /// `self.col.have[idx]` so the resident fp16 cache never serves a stale
    /// vector after a delete or an in-place vectorless overwrite.
    #[test]
    fn rb035_1_kill_and_stage_sentinel_clear_resident_have() {
        use crate::memory::{Memory, MemoryType, MNEMO_META_KIND};
        use crate::store::{KdfParams, Mnemo, MnemoConfig};
        use crate::RecallRequest;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resident_have.mnemo");
        let cfg = MnemoConfig {
            dimensions: 16,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, "pw", cfg).unwrap();

        let mut v1 = vec![0.0f32; 16];
        v1[2] = 1.0;
        let mut v2 = vec![0.0f32; 16];
        v2[5] = 1.0;

        let id1 = db
            .remember(Memory::new("fact one", MemoryType::Semantic, v1.clone()))
            .unwrap();
        let id2 = db
            .remember(Memory::new("fact two", MemoryType::Semantic, v2.clone()))
            .unwrap();
        db.flush().unwrap();

        // Populate resident fp16 column via recall.
        let _ = db
            .recall(&RecallRequest::new(v1.clone()).top_k(5).track_access(false))
            .unwrap();
        let idx1 = db.index.get(id1.0, &db.catalog).unwrap();
        let idx2 = db.index.get(id2.0, &db.catalog).unwrap();
        assert!(db.col.resident);
        assert!(db.col.have[idx1]);
        assert!(db.col.have[idx2]);

        // 1. Delete `id1` (`kill_vector`) must clear `have[idx1]`.
        db.delete(&id1).unwrap();
        assert!(!db.col.have[idx1], "kill_vector must clear col.have[idx]");

        // 2. In-place overwrite of `id2` with a vectorless essence record
        // (`stage_sentinel_vector`) must clear `have[idx2]` and return the
        // sentinel vector on read-back.
        let mut ess = Memory::new("now essence", MemoryType::Semantic, v2);
        ess.id = id2;
        ess.metadata
            .insert(MNEMO_META_KIND.into(), Value::String("essence".into()));
        ess.metadata
            .insert("_mnemo.section".into(), Value::String("state".into()));
        db.put(ess).unwrap();
        assert!(
            !db.col.have[idx2],
            "stage_sentinel_vector must clear col.have[idx]"
        );
        db.flush().unwrap();

        let got = db.get(&id2).unwrap();
        assert!(
            is_sentinel_f32(&got.vector),
            "read-back after vectorless overwrite must return sentinel vector, not stale cached vector"
        );
        assert_eq!(db.verify().unwrap(), db.len());
    }
}
