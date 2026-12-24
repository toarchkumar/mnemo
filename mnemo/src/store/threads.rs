//! Phase 12.7a: the thread archive (ingest, export, forget).

use super::*;

/// One incoming turn after chunking or truncation, ready to embed and
/// write (Phase 12.7a, split out for 12.7d's batch embed).
pub(super) struct PendingTurn {
    pub(super) turn_id: String,
    pub(super) role: String,
    pub(super) created_at: i64,
    pub(super) parts: Vec<String>,
    /// Texts sent to the embedder for this turn (identical to `parts` before
    /// any folded marker summary is appended, so real-text embeddings aren't
    /// diluted by tool names).
    pub(super) embed_parts: Vec<String>,
    /// Hex sha256 + original length, set only for a truncated
    /// tool-result turn. Applied to the single chunk the truncation
    /// yielded.
    pub(super) truncation: Option<(String, u64)>,
    /// v0.16.1: only markers ([`crate::transcript::is_marker_only`]): kept,
    /// with the sentinel vector, not embedded.
    pub(super) markers_only: bool,
    /// v0.24.0 (`decision.turn-markers-fold`): turn IDs of consecutive
    /// marker-only turns folded into this record, kept so re-ingesting the
    /// same transcript remains idempotent.
    pub(super) folded_turn_ids: Vec<String>,
}

/// Output of `Mnemo::plan_ingest`: the turns to write, the first free
/// `_mnemo.seq`, and the counts gathered so far (skips, chunking,
/// truncation).
pub(super) struct IngestPlan {
    pub(super) pending: Vec<PendingTurn>,
    pub(super) next_seq: u64,
    pub(super) report: IngestReport,
}

impl IngestPlan {
    /// Every text to embed, in write order (turns, then parts). A
    /// marker-only turn has none.
    pub(super) fn texts(&self) -> Vec<&str> {
        self.pending
            .iter()
            .filter(|p| !p.markers_only)
            .flat_map(|p| p.embed_parts.iter().map(String::as_str))
            .collect()
    }

    pub(super) fn text_count(&self) -> usize {
        self.pending
            .iter()
            .filter(|p| !p.markers_only)
            .map(|p| p.embed_parts.len())
            .sum()
    }
}

/// v0.24.0 (`decision.turn-markers-fold`, `REV-027.3`): flush a run of
/// consecutive marker-only turns into `pending`. When a preceding real-text
/// turn exists in `pending` and has room in its last chunk (and isn't a
/// truncated tool result whose sha256 describes the original bytes), append a
/// bounded `[folded N tool steps: …]` line onto it and record the absorbed
/// turn IDs in `folded_turn_ids`. Otherwise emit one standalone folded
/// marker-only record for the entire run.
fn flush_marker_run(
    pending: &mut Vec<PendingTurn>,
    run: &mut Vec<(String, String, i64, String)>,
    chunk_bytes: usize,
) {
    if run.is_empty() {
        return;
    }
    let contents: Vec<&str> = run.iter().map(|(_, _, _, c)| c.as_str()).collect();
    let summary = crate::transcript::format_folded_marker_summary(&contents);

    if let Some(last) = pending.last_mut() {
        if !last.markers_only
            && last.truncation.is_none()
            && last
                .parts
                .last()
                .is_some_and(|p| p.len() + 1 + summary.len() <= chunk_bytes)
        {
            if let Some(last_part) = last.parts.last_mut() {
                last_part.push('\n');
                last_part.push_str(&summary);
            }
            for (tid, _, _, _) in run.drain(..) {
                last.folded_turn_ids.push(tid);
            }
            return;
        }
    }

    let mut iter = run.drain(..);
    let (first_id, first_role, first_ts, _) = iter.next().expect("non-empty marker run");
    let folded_turn_ids: Vec<String> = iter.map(|(tid, _, _, _)| tid).collect();
    pending.push(PendingTurn {
        turn_id: first_id,
        role: first_role,
        created_at: first_ts,
        parts: vec![summary],
        embed_parts: Vec::new(),
        truncation: None,
        markers_only: true,
        folded_turn_ids,
    });
}

/// Hex-encode a byte slice. Low-dependency alternative to pulling in a
/// hex crate for the lone call site in `ingest_thread`'s SHA-256
/// recording.
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Return the longest UTF-8 prefix of `s` whose byte length is `<=
/// max_bytes`. Always lands on a `char` boundary.
fn take_utf8_prefix(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    // Walk forward through char indices; the last index whose byte
    // offset fits inside `max_bytes` tells us where to cut.
    let mut cut = 0usize;
    for (idx, _) in s.char_indices() {
        if idx > max_bytes {
            break;
        }
        cut = idx;
    }
    s[..cut].to_string()
}

fn chunk_utf8(s: &str, max_bytes: usize) -> Vec<String> {
    if s.len() <= max_bytes {
        return vec![s.to_string()];
    }
    let mut out = Vec::new();
    let mut rest = s;
    while rest.len() > max_bytes {
        let head = take_utf8_prefix(rest, max_bytes);
        let head_bytes = head.len();
        out.push(head);
        rest = &rest[head_bytes..];
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out
}

impl Mnemo {
    /// Ingest a batch of turns into the archive layer of `thread_id`.
    ///
    /// Each [`ThreadTurn`] becomes one or more `Episodic` records
    /// tagged with the usual thread-archive reserved-metadata set
    /// (`_mnemo.kind = "turn"`, `_mnemo.thread`, `_mnemo.turn_id`,
    /// `_mnemo.seq`, `_mnemo.role`). The ingest path is
    /// **idempotent** per `turn_id`: a turn whose `turn_id` already
    /// appears on a record in this thread is skipped, so re-running
    /// `ingest_thread` with an extended transcript appends only
    /// what's new.
    ///
    /// **Chunking.** A non-tool turn whose UTF-8 content exceeds
    /// [`THREAD_TURN_CHUNK_BYTES`] (8 KB) is split into chunks at
    /// char boundaries, each stored as its own record with
    /// `_mnemo.part = 0, 1, …` under the same `turn_id`.
    ///
    /// **Truncation.** A `role = "tool"` turn whose content exceeds
    /// [`THREAD_TOOL_RESULT_TRUNCATE_BYTES`] (16 KB) is stored
    /// truncated — the first 16 KB of UTF-8 goes into the record,
    /// and `_mnemo.sha256` + `_mnemo.length` capture the original
    /// hash and byte length so the full content can be recovered
    /// (or verified) out-of-band.
    ///
    /// **Embedding.** An embedder must be registered
    /// ([`Mnemo::set_embedder`]); the content strings (one per
    /// resulting chunk / truncated record) are batched into a single
    /// `embed()` call. A turn of nothing but transcript markers
    /// ([`MNEMO_META_MARKERS_ONLY`], v0.16.1) isn't embedded: it's kept
    /// with the sentinel vector, and `recall` never returns it.
    ///
    /// Call `self.flush()` after a successful ingest to persist.
    /// Enforce active inside-brain `policy.privacy` text rules (`secrets`,
    /// `pii`, `custom_patterns`) across incoming thread turns BEFORE planning
    /// or embedding (`RB-028.1`).
    fn enforce_turns_for_write(&mut self, turns: &[ThreadTurn]) -> Result<Vec<ThreadTurn>> {
        let policy = self.privacy_policy()?;
        if !policy.has_text_rules() {
            return Ok(turns.to_vec());
        }
        let mut cleaned = Vec::with_capacity(turns.len());
        for t in turns {
            let out = policy.evaluate_text(&t.content);
            if !out.rejected_classes.is_empty() {
                return Err(crate::PrivacyPolicy::format_reject_error(
                    &out.rejected_classes,
                ));
            }
            let mut copy = t.clone();
            if out.redacted_count > 0 {
                copy.content = out.text;
            }
            cleaned.push(copy);
        }
        Ok(cleaned)
    }

    /// Ingest raw conversation turns into `thread_id`, enforcing active privacy
    /// policy text rules before planning and batch-embedding all new chunks.
    pub fn ingest_thread(&mut self, thread_id: &str, turns: &[ThreadTurn]) -> Result<IngestReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let turns = self.enforce_turns_for_write(turns)?;
        let plan = self.plan_ingest(thread_id, &turns)?;
        if plan.pending.is_empty() {
            return Ok(plan.report);
        }
        // Batched embed: one round trip to the embedder for the whole
        // ingest, whatever the turn count. When `embed_turns` is `false`,
        // turns are stored vectorless (BM25-only) with zero embedder calls.
        let vectors = if !self.embed_turns {
            Vec::new()
        } else {
            let texts = plan.texts();
            let vectors = if texts.is_empty() {
                Vec::new()
            } else {
                let embedder = self.embedder.as_ref().ok_or_else(|| {
                    MnemoError::Invalid(
                        "ingest_thread: no embedder registered on this handle; call set_embedder first"
                            .into(),
                    )
                })?;
                embedder.embed(&texts)?
            };
            self.check_vectors("ingest_thread", &vectors, plan.text_count())?;
            vectors
        };
        self.apply_ingest(thread_id, plan, vectors, None)
    }

    /// v0.16.1: how many of `turns` aren't in `thread_id` yet, and would be
    /// written by an ingest. Unlike [`Mnemo::ingest_thread_texts`], it
    /// counts a marker-only turn, which has no text to embed. Writes
    /// nothing.
    pub fn ingest_thread_new_turns(
        &mut self,
        thread_id: &str,
        turns: &[ThreadTurn],
    ) -> Result<usize> {
        Ok(self.plan_ingest(thread_id, turns)?.pending.len())
    }

    /// MOBILE-1a: the texts [`Mnemo::ingest_thread`] would embed for
    /// `turns`, in order (one per new chunk or truncated record; turns
    /// already in the thread are skipped). With
    /// [`Mnemo::ingest_thread_with_vectors`] it splits an ingest in two, so
    /// a caller can run its embedder between the calls without holding
    /// anything the handle needs, as the UniFFI binding does. Empty when
    /// nothing is new. Writes nothing.
    pub fn ingest_thread_texts(
        &mut self,
        thread_id: &str,
        turns: &[ThreadTurn],
    ) -> Result<Vec<String>> {
        let turns = self.enforce_turns_for_write(turns)?;
        let plan = self.plan_ingest(thread_id, &turns)?;
        if !self.embed_turns {
            return Ok(Vec::new());
        }
        Ok(plan.texts().into_iter().map(str::to_string).collect())
    }

    /// MOBILE-1a: [`Mnemo::ingest_thread`] with caller-supplied vectors,
    /// one per text [`Mnemo::ingest_thread_texts`] returned for the same
    /// `thread_id` and `turns`, in the same order. No embedder is needed.
    /// The ingest is planned again here; if the thread changed in between
    /// (so the count no longer matches) it returns
    /// [`MnemoError::Invalid`] and writes nothing, and the caller can ask
    /// for the texts again.
    pub fn ingest_thread_with_vectors(
        &mut self,
        thread_id: &str,
        turns: &[ThreadTurn],
        vectors: &[Vec<f32>],
    ) -> Result<IngestReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let turns = self.enforce_turns_for_write(turns)?;
        let plan = self.plan_ingest(thread_id, &turns)?;
        if plan.pending.is_empty() && vectors.is_empty() {
            return Ok(plan.report);
        }
        if !self.embed_turns && vectors.is_empty() {
            return self.apply_ingest(thread_id, plan, Vec::new(), None);
        }
        self.check_vectors("ingest_thread_with_vectors", vectors, plan.text_count())?;
        self.apply_ingest(thread_id, plan, vectors.to_vec(), None)
    }

    /// Check a batch of embedder output before anything is written:
    /// one vector per input, the file's width, finite and non-zero.
    pub(super) fn check_vectors(
        &self,
        ctx: &str,
        vectors: &[Vec<f32>],
        expected: usize,
    ) -> Result<()> {
        if vectors.len() != expected {
            return Err(MnemoError::Invalid(format!(
                "{ctx}: embedder returned {} vectors for {expected} texts",
                vectors.len()
            )));
        }
        for v in vectors {
            self.check_vector(ctx, v)?;
        }
        Ok(())
    }

    /// The checks `put` applies to one vector, run up front so a batch
    /// can't fail half-way through its writes.
    pub(super) fn check_vector(&self, ctx: &str, v: &[f32]) -> Result<()> {
        if v.len() != self.dimensions {
            return Err(MnemoError::DimensionMismatch {
                expected: self.dimensions,
                got: v.len(),
            });
        }
        if embed::is_zero_vector(v) {
            return Err(MnemoError::Invalid(format!(
                "{ctx}: all-zero vector refused"
            )));
        }
        if v.iter().any(|x| !x.is_finite()) {
            return Err(MnemoError::Invalid(format!(
                "{ctx}: vector contains a non-finite value"
            )));
        }
        Ok(())
    }

    /// Planning half of [`Mnemo::ingest_thread`]: validate the turns, skip
    /// the ones already archived, and chunk or truncate the rest. Reads
    /// only; nothing is written.
    pub(super) fn plan_ingest(
        &mut self,
        thread_id: &str,
        turns: &[ThreadTurn],
    ) -> Result<IngestPlan> {
        if thread_id.is_empty() {
            return Err(MnemoError::Invalid(
                "ingest_thread: 'thread_id' must not be empty".into(),
            ));
        }
        // FMT-9b.2: v9 chunks fit one packed page with their metadata.
        let chunk_bytes = if self.is_v9() {
            V9_TURN_CHUNK_BYTES
        } else {
            THREAD_TURN_CHUNK_BYTES
        };
        let mut report = IngestReport::default();
        if turns.is_empty() {
            return Ok(IngestPlan {
                pending: Vec::new(),
                next_seq: 0,
                report,
            });
        }

        // Build the set of turn_ids already in this thread so the
        // idempotence check is O(1) per incoming turn. First-pass
        // cost: one decrypt per existing thread record. A future v9
        // format bump can move `_mnemo.turn_id` into the catalog row
        // and drop this scan.
        // R-004.2: the turn ids already archived and the next `_mnemo.seq`
        // come from the handle caches: one lazy scan per handle, then O(1)
        // per ingest instead of two full decrypt scans each time.
        self.ensure_key_caches()?;
        self.warm_thread(thread_id)?;
        let cached = self.layers.as_ref().and_then(|l| l.threads.get(thread_id));
        let existing_turn_ids: std::collections::HashSet<&str> = cached
            .map(|tc| tc.turns.keys().map(String::as_str).collect())
            .unwrap_or_default();
        // A repeat ingest continues the sequence instead of restarting at 0.
        let next_seq = cached.and_then(|tc| tc.max_seq).map_or(0, |n| n + 1);

        // Determine each incoming turn's final text pieces (post-
        // chunking / truncation) before any writes, so the caller can
        // embed the whole batch in one `embed()` call. Consecutive
        // marker-only turns are folded (v0.24.0 `decision.turn-markers-fold`).
        let mut pending: Vec<PendingTurn> = Vec::new();
        let mut marker_run: Vec<(String, String, i64, String)> = Vec::new();
        let now = memory::now_secs();
        for t in turns {
            if t.turn_id.is_empty() {
                return Err(MnemoError::Invalid(
                    "ingest_thread: turn_id must not be empty".into(),
                ));
            }
            if existing_turn_ids.contains(t.turn_id.as_str()) {
                report.skipped_existing_turns += 1;
                continue;
            }
            if crate::transcript::is_marker_only(&t.content) {
                marker_run.push((
                    t.turn_id.clone(),
                    t.role.clone(),
                    t.timestamp.unwrap_or(now),
                    t.content.clone(),
                ));
                continue;
            }
            flush_marker_run(&mut pending, &mut marker_run, chunk_bytes);
            let content_bytes = t.content.len();
            let is_tool = t.role == "tool";
            let (parts, truncation) =
                if is_tool && content_bytes > THREAD_TOOL_RESULT_TRUNCATE_BYTES {
                    report.truncated_turns += 1;
                    let hash = {
                        use sha2::{Digest, Sha256};
                        let h = Sha256::digest(t.content.as_bytes());
                        hex_encode(&h)
                    };
                    let truncated = take_utf8_prefix(&t.content, THREAD_TOOL_RESULT_TRUNCATE_BYTES);
                    (vec![truncated], Some((hash, content_bytes as u64)))
                } else if content_bytes > chunk_bytes {
                    report.chunked_turns += 1;
                    (chunk_utf8(&t.content, chunk_bytes), None)
                } else {
                    (vec![t.content.clone()], None)
                };
            let embed_parts = parts.clone();
            pending.push(PendingTurn {
                turn_id: t.turn_id.clone(),
                role: t.role.clone(),
                created_at: t.timestamp.unwrap_or(now),
                markers_only: false,
                parts,
                embed_parts,
                truncation,
                folded_turn_ids: Vec::new(),
            });
        }
        flush_marker_run(&mut pending, &mut marker_run, chunk_bytes);
        Ok(IngestPlan {
            pending,
            next_seq,
            report,
        })
    }

    /// Write half of [`Mnemo::ingest_thread`]. `vectors` holds one vector
    /// per text of `plan.texts()`, already checked. `ttl` stamps every
    /// new record (the `commit_deltas` `ExpireAfter` policy).
    pub(super) fn apply_ingest(
        &mut self,
        thread_id: &str,
        plan: IngestPlan,
        vectors: Vec<Vec<f32>>,
        ttl: Option<i64>,
    ) -> Result<IngestReport> {
        let IngestPlan {
            pending,
            mut next_seq,
            mut report,
        } = plan;
        // Order: each pending turn's chunks in part order; each turn
        // gets a single `_mnemo.seq` slot, so `_mnemo.part`
        // disambiguates chunks of the same turn.
        let mut vectors = vectors.into_iter();
        let sentinel = self.sentinel_vector();
        for p in &pending {
            let this_seq = next_seq;
            next_seq += 1;
            for (part_idx, part_text) in p.parts.iter().enumerate() {
                let vec = if p.markers_only || !self.embed_turns {
                    sentinel.clone()
                } else {
                    vectors.next().ok_or_else(|| {
                        MnemoError::Invalid("ingest_thread: ran out of vectors".into())
                    })?
                };
                let mut m =
                    Memory::new(part_text.clone(), MemoryType::Episodic, vec).with_importance(0.5);
                if let Some(t) = ttl {
                    m = m.with_ttl(t);
                }
                m.created_at = p.created_at;
                m.accessed_at = p.created_at;
                m.metadata.insert(
                    MNEMO_META_KIND.into(),
                    Value::String(MNEMO_META_KIND_TURN.into()),
                );
                m.metadata.insert(
                    MNEMO_META_THREAD.into(),
                    Value::String(thread_id.to_string()),
                );
                m.metadata
                    .insert(MNEMO_META_TURN_ID.into(), Value::String(p.turn_id.clone()));
                m.metadata
                    .insert(MNEMO_META_SEQ.into(), Value::Number(this_seq.into()));
                m.metadata
                    .insert(MNEMO_META_ROLE.into(), Value::String(p.role.clone()));
                if p.parts.len() > 1 {
                    m.metadata.insert(
                        MNEMO_META_PART.into(),
                        Value::Number((part_idx as u64).into()),
                    );
                }
                if p.markers_only {
                    m.metadata
                        .insert(MNEMO_META_MARKERS_ONLY.into(), Value::Bool(true));
                }
                if part_idx == 0 && !p.folded_turn_ids.is_empty() {
                    m.metadata.insert(
                        MNEMO_META_FOLDED_TURN_IDS.into(),
                        Value::Array(
                            p.folded_turn_ids
                                .iter()
                                .cloned()
                                .map(Value::String)
                                .collect(),
                        ),
                    );
                }
                if let Some((sha, len)) = &p.truncation {
                    m.metadata
                        .insert(MNEMO_META_SHA256.into(), Value::String(sha.clone()));
                    m.metadata
                        .insert(MNEMO_META_LENGTH.into(), Value::Number((*len).into()));
                }
                self.put(m)?;
                report.added_records += 1;
            }
        }
        Ok(report)
    }

    /// Export the archive layer for `thread_id` in `_mnemo.seq`
    /// order. Each entry is the Memory as stored; chunks of a
    /// multi-part turn come out in `_mnemo.part` order within their
    /// `_mnemo.seq`. The record `.content` is the text that was
    /// stored (post-chunking / post-truncation); callers that need
    /// the pre-truncation original should round-trip via
    /// `_mnemo.sha256` + `_mnemo.length`.
    pub fn thread_export(&mut self, thread_id: &str) -> Result<Vec<Memory>> {
        // R-004.2: the thread's own records, from the handle caches.
        // FMT-9e: a cold thread's records were just decoded to warm it;
        // reuse them instead of decoding (and decompressing) twice.
        let (entries, mut decoded) = self.thread_entries_decoded(thread_id)?;
        let mut out: Vec<Memory> = Vec::new();
        for e in &entries {
            let m = match decoded.remove(&e.id) {
                Some(m) => self.finish_memory(e, m)?,
                None => self.read_memory(e)?,
            };
            if m.metadata.get(MNEMO_META_THREAD).and_then(|v| v.as_str()) != Some(thread_id) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str())
                != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            out.push(m);
        }
        out.sort_by(|a, b| {
            let seq_a = a
                .metadata
                .get(MNEMO_META_SEQ)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let seq_b = b
                .metadata
                .get(MNEMO_META_SEQ)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let part_a = a
                .metadata
                .get(MNEMO_META_PART)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let part_b = b
                .metadata
                .get(MNEMO_META_PART)
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            seq_a.cmp(&seq_b).then_with(|| part_a.cmp(&part_b))
        });
        Ok(out)
    }

    /// Export a thread's archive in the **ingest shape** (Phase 12.7d):
    /// one [`ExportedTurn`] per source turn, in `_mnemo.seq` order, with
    /// a chunked turn's parts joined back into one `content`. Passing
    /// the result back to [`Mnemo::ingest_thread`] for the same thread
    /// skips every turn; for a new thread it re-creates the same records.
    /// This is what Python `db.thread_export`, MCP `thread_export` and
    /// `mnemo thread export` return; [`Mnemo::thread_export`] still
    /// returns the raw records.
    pub fn thread_export_turns(&mut self, thread_id: &str) -> Result<Vec<ExportedTurn>> {
        let records = self.thread_export(thread_id)?;
        let mut out: Vec<ExportedTurn> = Vec::new();
        let mut last_seq: Option<u64> = None;
        for m in records {
            let meta_str = |k: &str| {
                m.metadata
                    .get(k)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let seq = m.metadata.get(MNEMO_META_SEQ).and_then(|v| v.as_u64());
            // Records are sorted by (seq, part), so the parts of one turn
            // are adjacent and share a seq.
            if seq.is_some() && seq == last_seq {
                if let Some(prev) = out.last_mut() {
                    prev.content.push_str(&m.content);
                    continue;
                }
            }
            last_seq = seq;
            out.push(ExportedTurn {
                turn_id: meta_str(MNEMO_META_TURN_ID),
                role: meta_str(MNEMO_META_ROLE),
                timestamp: m.created_at,
                sha256: m
                    .metadata
                    .get(MNEMO_META_SHA256)
                    .and_then(|v| v.as_str())
                    .map(String::from),
                original_length: m.metadata.get(MNEMO_META_LENGTH).and_then(|v| v.as_u64()),
                content: m.content,
            });
        }
        Ok(out)
    }

    /// Soft-delete every record in the archive layer of `thread_id`.
    /// Returns the number of records marked deleted. Permanent
    /// removal still requires a subsequent `compact_file`, same as
    /// any `Mnemo::delete`.
    ///
    /// Does **not** touch `_mnemo.kind = "essence"` records or other
    /// non-turn metadata the thread may carry — only `_mnemo.kind =
    /// "turn"` records matching the thread id.
    pub fn thread_forget(&mut self, thread_id: &str) -> Result<usize> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        // Collect first, then delete — can't hold catalog borrows
        // across `self.delete`.
        let entries = self.thread_entries(thread_id)?;
        let mut victims: Vec<Memory> = Vec::new();
        for e in &entries {
            let m = self.read_memory(e)?;
            if m.metadata.get(MNEMO_META_THREAD).and_then(|v| v.as_str()) != Some(thread_id) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str())
                != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            victims.push(m);
        }
        let n = victims.len();
        // Each turn's tombstone names its thread and turn id, from the
        // record already read here.
        for m in victims {
            let id = m.id;
            self.delete_inner(&id, Some(m), true)?;
        }
        Ok(n)
    }

    // --- v0.24.0 (`REV-021.4`, `REV-027.1`): L1/L2 thread foraging ---

    /// v0.24.0 (`REV-021.4`, `REV-027.1`): list archived threads newest-first
    /// with turn counts, real (non-marker) turn counts, timestamp range, and
    /// essence preview. Strictly read-only.
    pub fn thread_list(&mut self, limit: Option<usize>) -> Result<Vec<ThreadSummary>> {
        use super::records::{ROW_KIND_ESSENCE, ROW_KIND_TURN};
        use std::collections::BTreeMap;

        let now = memory::now_secs();
        let vis = crate::memory::VisibilitySet::DEFAULT;

        struct Acc {
            first_ts: i64,
            last_ts: i64,
            seqs: std::collections::BTreeSet<u64>,
            real_seqs: std::collections::BTreeSet<u64>,
            essence_items: usize,
            essence_preview: Option<(u8, i64, String)>,
        }

        let mut map: BTreeMap<String, Acc> = BTreeMap::new();

        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_TURN || r.kind == ROW_KIND_ESSENCE)
            })
            .cloned()
            .collect();

        for e in entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now) || !vis.shows(&m) {
                continue;
            }
            let Some(kind) = m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) else {
                continue;
            };
            let Some(tid) = m.metadata.get(MNEMO_META_THREAD).and_then(Value::as_str) else {
                continue;
            };
            if kind == MNEMO_META_KIND_TURN {
                let seq = m
                    .metadata
                    .get(MNEMO_META_SEQ)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let is_marker = m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
                    || crate::transcript::is_marker_only(&m.content);
                let acc = map.entry(tid.to_string()).or_insert_with(|| Acc {
                    first_ts: m.created_at,
                    last_ts: m.created_at,
                    seqs: std::collections::BTreeSet::new(),
                    real_seqs: std::collections::BTreeSet::new(),
                    essence_items: 0,
                    essence_preview: None,
                });
                acc.first_ts = acc.first_ts.min(m.created_at);
                acc.last_ts = acc.last_ts.max(m.created_at);
                acc.seqs.insert(seq);
                if !is_marker {
                    acc.real_seqs.insert(seq);
                }
            } else if kind == MNEMO_META_KIND_ESSENCE {
                let acc = map.entry(tid.to_string()).or_insert_with(|| Acc {
                    first_ts: m.created_at,
                    last_ts: m.created_at,
                    seqs: std::collections::BTreeSet::new(),
                    real_seqs: std::collections::BTreeSet::new(),
                    essence_items: 0,
                    essence_preview: None,
                });
                acc.first_ts = acc.first_ts.min(m.created_at);
                acc.last_ts = acc.last_ts.max(m.created_at);
                acc.essence_items += 1;
                let sec = m
                    .metadata
                    .get(MNEMO_META_SECTION)
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let is_open = m.metadata.get(MNEMO_META_STATUS).and_then(Value::as_str)
                    != Some(essence_status::RESOLVED);
                let rank: u8 = match (sec, is_open) {
                    ("intent", true) => 0,
                    ("state", true) => 1,
                    ("next", true) => 2,
                    (_, true) => 3,
                    _ => 4,
                };
                let preview = one_line_clipped(&m.content, 140);
                let replace = match &acc.essence_preview {
                    None => true,
                    Some((prev_rank, prev_ts, _)) => {
                        rank < *prev_rank || (rank == *prev_rank && m.created_at > *prev_ts)
                    }
                };
                if replace && !preview.is_empty() {
                    acc.essence_preview = Some((rank, m.created_at, preview));
                }
            }
        }

        let mut out: Vec<ThreadSummary> = map
            .into_iter()
            .map(|(thread_id, acc)| ThreadSummary {
                thread_id,
                first_ts: acc.first_ts,
                last_ts: acc.last_ts,
                turn_count: acc.seqs.len(),
                real_turn_count: acc.real_seqs.len(),
                essence_items: acc.essence_items,
                essence_preview: acc.essence_preview.map(|(_, _, s)| s),
            })
            .collect();

        out.sort_by(|a, b| {
            b.last_ts
                .cmp(&a.last_ts)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });
        if let Some(lim) = limit.filter(|&n| n > 0) {
            out.truncate(lim);
        }
        Ok(out)
    }

    /// v0.24.0 (`REV-021.4`, `REV-027.1`): lexical / hybrid search over
    /// **non-marker** thread turns returning compact snippets with
    /// `(thread_id, turn_seq, role, created_at, score)`.
    ///
    /// Strictly read-only, and **never** indexes turns into the main fact BM25
    /// index (keeping fact BM25 IDF/avgdl 100% unpolluted).
    pub fn thread_search(&mut self, req: &ThreadSearchRequest) -> Result<Vec<ThreadSearchHit>> {
        use super::records::ROW_KIND_TURN;
        use std::collections::{BTreeMap, HashMap};

        if req.context_turns > MAX_THREAD_SEARCH_CONTEXT_TURNS {
            return Err(MnemoError::Invalid(format!(
                "thread_search: context_turns ({}) exceeds maximum of {MAX_THREAD_SEARCH_CONTEXT_TURNS}",
                req.context_turns
            )));
        }
        let query_trimmed = req.query.trim();
        if query_trimmed.is_empty() && req.query_vector.is_none() {
            return Ok(Vec::new());
        }
        let top_k = if req.top_k == 0 { 10 } else { req.top_k };
        let now = memory::now_secs();

        // Collect candidate turn records (optionally narrowed to one thread).
        let entries: Vec<CatalogEntry> = if let Some(tid) = req.thread.as_deref() {
            self.thread_entries(tid)?
        } else {
            self.catalog
                .iter()
                .filter(|e| !e.deleted)
                .filter(|e| e.v9.is_none_or(|r| r.kind == ROW_KIND_TURN))
                .cloned()
                .collect()
        };

        // Reassemble multi-part turns by `(thread_id, seq)` and filter out
        // marker-only turns.
        struct TurnDoc {
            thread_id: String,
            seq: u64,
            turn_id: String,
            role: String,
            created_at: i64,
            parts: Vec<(u64, String)>,
            vector: Option<Vec<f32>>,
            markers_only: bool,
        }

        let need_vec = req.query_vector.is_some();
        let mut docs_map: BTreeMap<(String, u64), TurnDoc> = BTreeMap::new();
        for e in entries {
            let has_vec =
                e.v9.is_none_or(|r| r.vec_page != 0 || self.has_hot_vector(&e));
            let load_vec = need_vec && has_vec;
            let m = if load_vec {
                self.read_memory(&e)?
            } else {
                self.read_memory_meta(&e)?
            };
            if m.is_expired(now) || !req.visibility.shows(&m) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            let Some(tid) = m.metadata.get(MNEMO_META_THREAD).and_then(Value::as_str) else {
                continue;
            };
            if let Some(want) = req.thread.as_deref() {
                if tid != want {
                    continue;
                }
            }
            let seq = m
                .metadata
                .get(MNEMO_META_SEQ)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let part = m
                .metadata
                .get(MNEMO_META_PART)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let is_marker = m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true));
            let turn_id = m
                .metadata
                .get(MNEMO_META_TURN_ID)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let role = m
                .metadata
                .get(MNEMO_META_ROLE)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let entry = docs_map
                .entry((tid.to_string(), seq))
                .or_insert_with(|| TurnDoc {
                    thread_id: tid.to_string(),
                    seq,
                    turn_id,
                    role,
                    created_at: m.created_at,
                    parts: Vec::new(),
                    vector: None,
                    markers_only: is_marker,
                });
            if !is_marker {
                entry.markers_only = false;
            }
            if load_vec
                && part == 0
                && !embed::is_zero_vector(&m.vector)
                && !super::records::is_sentinel_f32(&m.vector)
            {
                entry.vector = Some(m.vector);
            }
            entry.parts.push((part, m.content));
        }

        struct ReadyTurn {
            thread_id: String,
            seq: u64,
            turn_id: String,
            role: String,
            created_at: i64,
            content: String,
            vector: Option<Vec<f32>>,
            tf: HashMap<String, usize>,
            len: usize,
        }

        let query_terms: Vec<String> = {
            let mut seen = std::collections::BTreeSet::new();
            crate::text::tokenize_with(crate::text::Tokenizer::V2, query_trimmed)
                .into_iter()
                .filter(|t| seen.insert(t.clone()))
                .collect()
        };
        let query_idents: Vec<String> = crate::ident::identifiers(query_trimmed);

        let mut ready: Vec<ReadyTurn> = Vec::new();
        let mut df: HashMap<String, usize> = HashMap::new();
        let mut total_len: usize = 0;

        for (_, mut doc) in docs_map {
            if doc.markers_only {
                continue;
            }
            doc.parts.sort_by_key(|(p, _)| *p);
            let content: String = doc
                .parts
                .into_iter()
                .map(|(_, c)| c)
                .collect::<Vec<_>>()
                .join("");
            if crate::transcript::is_marker_only(&content) {
                continue;
            }
            let toks = crate::text::tokenize_with(crate::text::Tokenizer::V2, &content);
            let len = toks.len();
            total_len += len;
            let mut tf: HashMap<String, usize> = HashMap::new();
            for t in toks {
                *tf.entry(t).or_insert(0) += 1;
            }
            for qt in &query_terms {
                if tf.contains_key(qt) {
                    *df.entry(qt.clone()).or_insert(0) += 1;
                }
            }
            ready.push(ReadyTurn {
                thread_id: doc.thread_id,
                seq: doc.seq,
                turn_id: doc.turn_id,
                role: doc.role,
                created_at: doc.created_at,
                content,
                vector: doc.vector,
                tf,
                len,
            });
        }

        if ready.is_empty() {
            return Ok(Vec::new());
        }

        let n_docs = ready.len() as f32;
        let avgdl = (total_len as f32 / n_docs).max(1.0);
        let k1 = 1.2f32;
        let b = 0.75f32;

        // Per-thread ordered turn indices (already sorted by `seq` ascending
        // because `ready` is built from `BTreeMap<(thread_id, seq), _>` and
        // already filtered for visibility, expiry, and non-marker content).
        let mut by_thread: HashMap<&str, Vec<usize>> = HashMap::new();
        if req.context_turns > 0 {
            for (idx, doc) in ready.iter().enumerate() {
                by_thread
                    .entry(doc.thread_id.as_str())
                    .or_default()
                    .push(idx);
            }
        }

        // RB-029.1: hoist read-time redaction (`sanitize_for_share` + active
        // `policy.privacy` text rules coerced to `Redact`) above Phase 1 so
        // BOTH primary `hit.snippet` and `preceding_context` enforce identical
        // secret/PII/home-path redaction across Rust, CLI, MCP, Python, and Node.
        let active_pol = self.privacy_policy()?;
        let redact_pol = crate::PrivacyPolicy {
            secrets: if active_pol.secrets != crate::PolicyMode::Off {
                crate::PolicyMode::Redact
            } else {
                crate::PolicyMode::Off
            },
            pii: if active_pol.pii != crate::PolicyMode::Off {
                crate::PolicyMode::Redact
            } else {
                crate::PolicyMode::Off
            },
            custom_mode: if active_pol.custom_mode != crate::PolicyMode::Off {
                crate::PolicyMode::Redact
            } else {
                crate::PolicyMode::Off
            },
            custom_patterns: active_pol.custom_patterns,
            ignore: Vec::new(),
            protect_read_only: Vec::new(),
        };
        let sanitize_turn = |raw: &str| -> String {
            let flat: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let base = crate::redact::sanitize_for_share(&flat);
            if redact_pol.has_text_rules() {
                redact_pol.evaluate_text(&base).text
            } else {
                base
            }
        };

        let mut scored: Vec<ThreadSearchHit> = Vec::new();
        for doc in &ready {
            let mut lex = 0.0f32;
            for qt in &query_terms {
                if let Some(&freq) = doc.tf.get(qt) {
                    let df_t = *df.get(qt).unwrap_or(&0) as f32;
                    let idf = ((n_docs - df_t + 0.5) / (df_t + 0.5) + 1.0).ln().max(0.0);
                    let f = freq as f32;
                    let denom = f + k1 * (1.0 - b + b * (doc.len as f32 / avgdl));
                    lex += idf * ((f * (k1 + 1.0)) / denom.max(1e-6));
                }
            }
            for ident in &query_idents {
                if doc.content.contains(ident.as_str()) {
                    lex += 0.5;
                }
            }
            let cos = match (&req.query_vector, &doc.vector) {
                (Some(qv), Some(dv)) => cosine_sim_f32(qv, dv),
                _ => 0.0,
            };
            let matched = if req.query_vector.is_some() && !query_terms.is_empty() {
                lex > 0.0 || cos >= 0.25
            } else if req.query_vector.is_some() {
                cos >= 0.25
            } else {
                lex > 0.0
            };
            if !matched {
                continue;
            }
            let score = lex + cos;
            let clean = sanitize_turn(&doc.content);
            let snippet = build_turn_snippet(&clean, &query_terms, &query_idents, 240);
            scored.push(ThreadSearchHit {
                thread_id: doc.thread_id.clone(),
                turn_seq: doc.seq,
                turn_id: doc.turn_id.clone(),
                role: doc.role.clone(),
                created_at: doc.created_at,
                score,
                snippet,
                preceding_context: Vec::new(),
            });
        }

        scored.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| b.created_at.cmp(&a.created_at))
                .then_with(|| a.thread_id.cmp(&b.thread_id))
                .then_with(|| a.turn_seq.cmp(&b.turn_seq))
        });
        scored.truncate(top_k);

        // Phase 1: prioritize primary matched hits inside `max_bytes` so
        // preceding context NEVER displaces a primary hit (`REV-038.1`).
        let mut used = 0usize;
        let mut hits = if req.max_bytes > 0 {
            let mut bounded = Vec::with_capacity(scored.len());
            for mut hit in scored {
                let row_bytes = hit.thread_id.len() + hit.role.len() + hit.snippet.len() + 32;
                if !bounded.is_empty() && used + row_bytes > req.max_bytes {
                    break;
                }
                if bounded.is_empty() && row_bytes > req.max_bytes {
                    let allow = req
                        .max_bytes
                        .saturating_sub(hit.thread_id.len() + 32)
                        .max(32);
                    hit.snippet = clip_utf8_ellipsis(&hit.snippet, allow);
                }
                used += hit.thread_id.len() + hit.role.len() + hit.snippet.len() + 32;
                bounded.push(hit);
            }
            bounded
        } else {
            scored
        };

        // Phase 2: attach up to `context_turns` preceding same-thread,
        // non-marker, visibility/expiry-filtered turns within remaining
        // `max_bytes`, sanitized and UTF-8-clipped to `<= 200` bytes each.
        if req.context_turns > 0 && !hits.is_empty() {
            let sanitize_ctx = |raw: &str| -> String {
                clip_utf8_ellipsis(&sanitize_turn(raw), THREAD_CONTEXT_SNIPPET_MAX_BYTES)
            };

            for hit in &mut hits {
                let Some(thread_indices) = by_thread.get(hit.thread_id.as_str()) else {
                    continue;
                };
                // Walk backwards over strictly earlier same-thread turns
                // (`seq < hit.turn_seq`) so if remaining budget only fits 1
                // of N context turns we keep the immediately preceding turn.
                let mut attached: Vec<TurnContextSnippet> = Vec::new();
                for &idx in thread_indices.iter().rev() {
                    let prev = &ready[idx];
                    if prev.seq >= hit.turn_seq {
                        continue;
                    }
                    let content = sanitize_ctx(&prev.content);
                    let ctx_bytes = prev.role.len() + content.len() + 16;
                    if req.max_bytes > 0 && used + ctx_bytes > req.max_bytes {
                        break;
                    }
                    used += ctx_bytes;
                    attached.push(TurnContextSnippet {
                        seq: prev.seq,
                        role: prev.role.clone(),
                        content,
                    });
                    if attached.len() >= req.context_turns {
                        break;
                    }
                }
                attached.reverse();
                hit.preceding_context = attached;
            }
        }

        Ok(hits)
    }

    /// v0.24.0 (`REV-021.4`, `REV-027.1`): ranged, byte-budgeted read of a
    /// thread's turns in `_mnemo.seq` order. Strictly read-only; sets
    /// `truncated = true` and `next_seq` when cut to `max_bytes`.
    pub fn thread_read(
        &mut self,
        thread_id: &str,
        from_seq: Option<u64>,
        to_seq: Option<u64>,
        max_bytes: usize,
    ) -> Result<ThreadReadResult> {
        let budget = if max_bytes == 0 { 8_192 } else { max_bytes };
        let vis = crate::memory::VisibilitySet::DEFAULT;
        let now = memory::now_secs();
        let records = self.thread_export(thread_id)?;

        // Merge multi-part records per `seq`, preserving visibility/expiry filter.
        let mut all_turns: Vec<ThreadReadTurn> = Vec::new();
        for m in records {
            if m.is_expired(now) || !vis.shows(&m) {
                continue;
            }
            let seq = m
                .metadata
                .get(MNEMO_META_SEQ)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if let Some(lo) = from_seq {
                if seq < lo {
                    continue;
                }
            }
            if let Some(hi) = to_seq {
                if seq > hi {
                    continue;
                }
            }
            let is_marker = m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
                || crate::transcript::is_marker_only(&m.content);
            if let Some(last) = all_turns.last_mut() {
                if last.turn_seq == seq {
                    last.content.push_str(&m.content);
                    if !is_marker {
                        last.markers_only = false;
                    }
                    continue;
                }
            }
            let turn_id = m
                .metadata
                .get(MNEMO_META_TURN_ID)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let role = m
                .metadata
                .get(MNEMO_META_ROLE)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            all_turns.push(ThreadReadTurn {
                turn_seq: seq,
                turn_id,
                role,
                created_at: m.created_at,
                markers_only: is_marker,
                content: m.content,
            });
        }

        let total_turns_in_range = all_turns.len();
        let mut turns = Vec::new();
        let mut used = 0usize;
        let mut truncated = false;
        let mut next_seq = None;

        for mut t in all_turns {
            let cost = t.content.len() + t.role.len() + t.turn_id.len() + 24;
            if !turns.is_empty() && used + cost > budget {
                truncated = true;
                next_seq = Some(t.turn_seq);
                break;
            }
            if turns.is_empty() && cost > budget {
                let allow = budget
                    .saturating_sub(t.role.len() + t.turn_id.len() + 40)
                    .max(32);
                t.content = format!("{} [truncated]", clip_utf8_ellipsis(&t.content, allow));
                truncated = true;
                next_seq = Some(t.turn_seq + 1);
                turns.push(t);
                break;
            }
            used += cost;
            turns.push(t);
        }

        let returned_turns = turns.len();
        Ok(ThreadReadResult {
            thread_id: thread_id.to_string(),
            total_turns_in_range,
            returned_turns,
            truncated,
            next_seq,
            turns,
        })
    }
}

/// v0.24.0 (`REV-021.4`, `REV-027.1`): one thread summary returned by
/// [`Mnemo::thread_list`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ThreadSummary {
    /// Thread identifier (e.g. `claude-code:<id>` or `antigravity:<id>`).
    pub thread_id: String,
    /// Earliest turn or essence timestamp in unix seconds.
    pub first_ts: i64,
    /// Latest turn or essence timestamp in unix seconds.
    pub last_ts: i64,
    /// Total logical turns archived in this thread.
    pub turn_count: usize,
    /// Non-marker (real text) turns archived in this thread.
    pub real_turn_count: usize,
    /// Live visible essence items scoped to this thread.
    pub essence_items: usize,
    /// Short preview of the highest-priority open essence item, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub essence_preview: Option<String>,
}

/// Maximum number of preceding context turns allowed in [`ThreadSearchRequest::context_turns`] (`REV-038.1`).
pub const MAX_THREAD_SEARCH_CONTEXT_TURNS: usize = 3;

/// Maximum UTF-8 byte length for each [`TurnContextSnippet::content`] (`REV-037.1`, `REV-038.1`).
pub const THREAD_CONTEXT_SNIPPET_MAX_BYTES: usize = 200;

/// v0.29.0 (`REV-037.1`, `REV-038.1`): compact sanitized preceding-turn
/// context snippet attached to a [`ThreadSearchHit`] when
/// [`ThreadSearchRequest::context_turns`] is `> 0`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
pub struct TurnContextSnippet {
    /// Turn sequence number (`_mnemo.seq`, strictly `< hit.turn_seq`).
    pub seq: u64,
    /// Turn role (`user`, `assistant`, `tool`, etc.).
    pub role: String,
    /// Sanitized single-line UTF-8-safe snippet (`<= 200` bytes).
    pub content: String,
}

/// v0.24.0 (`REV-021.4`, `REV-027.1`): query parameters for
/// [`Mnemo::thread_search`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ThreadSearchRequest {
    /// Lexical query text (tokenized with the identifier-aware V2 tokenizer).
    pub query: String,
    /// Optional query vector for hybrid lexical + cosine turn search.
    pub query_vector: Option<Vec<f32>>,
    /// Optional thread ID filter.
    pub thread: Option<String>,
    /// Maximum hits to return (default 10).
    pub top_k: usize,
    /// Optional UTF-8 byte budget across returned hits (`0` = unbounded).
    pub max_bytes: usize,
    /// Visibility filter (defaults to public + team).
    pub visibility: crate::memory::VisibilitySet,
    /// v0.29.0 (`REV-037.1`, `REV-038.1`): number of immediately preceding
    /// same-thread, non-marker, visible turns to attach as sanitized `<= 200 B`
    /// snippets (`0..=3`, default `0`).
    pub context_turns: usize,
}

impl ThreadSearchRequest {
    /// Create a lexical turn-search request.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            query_vector: None,
            thread: None,
            top_k: 10,
            max_bytes: 0,
            visibility: crate::memory::VisibilitySet::DEFAULT,
            context_turns: 0,
        }
    }

    /// Attach an optional embedding vector for hybrid search.
    pub fn with_vector(mut self, v: Vec<f32>) -> Self {
        self.query_vector = Some(v);
        self
    }

    /// Restrict search to one thread ID.
    pub fn thread(mut self, thread: impl Into<String>) -> Self {
        self.thread = Some(thread.into());
        self
    }

    /// Maximum hits to return.
    pub fn top_k(mut self, k: usize) -> Self {
        self.top_k = k;
        self
    }

    /// Optional UTF-8 byte budget across returned hits.
    pub fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// Set the visibility levels included.
    pub fn visibility(mut self, vis: crate::memory::VisibilitySet) -> Self {
        self.visibility = vis;
        self
    }

    /// Include up to `n` (`0..=3`) immediately preceding same-thread non-marker
    /// turns as sanitized `<= 200 B` context snippets (`REV-037.1`, `REV-038.1`).
    pub fn context_turns(mut self, n: usize) -> Self {
        self.context_turns = n;
        self
    }
}

/// v0.24.0 (`REV-021.4`, `REV-027.1`): one turn match returned by
/// [`Mnemo::thread_search`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ThreadSearchHit {
    /// Owning thread ID.
    pub thread_id: String,
    /// Turn sequence number (`_mnemo.seq`) for ranged follow-up via `thread_read`.
    pub turn_seq: u64,
    /// Turn identifier (`_mnemo.turn_id`).
    pub turn_id: String,
    /// Turn role (`user`, `assistant`, `tool`, etc.).
    pub role: String,
    /// Creation timestamp (unix seconds).
    pub created_at: i64,
    /// Combined lexical (+ optional semantic) relevance score.
    pub score: f32,
    /// Compact snippet centered around the first match.
    pub snippet: String,
    /// v0.29.0 (`REV-037.1`, `REV-038.1`): immediately preceding same-thread
    /// non-marker turns in chronological (`seq` ascending) order. Omitted from
    /// JSON when empty so `context_turns == 0` stays byte-identical to v0.28.0.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preceding_context: Vec<TurnContextSnippet>,
}

/// v0.24.0 (`REV-021.4`, `REV-027.1`): one ordered turn returned by
/// [`Mnemo::thread_read`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ThreadReadTurn {
    /// Turn sequence number (`_mnemo.seq`).
    pub turn_seq: u64,
    /// Turn identifier (`_mnemo.turn_id`).
    pub turn_id: String,
    /// Turn role.
    pub role: String,
    /// Creation timestamp (unix seconds).
    pub created_at: i64,
    /// Whether the turn consists only of transcript markers.
    pub markers_only: bool,
    /// Turn content (multi-part chunks joined).
    pub content: String,
}

/// v0.24.0 (`REV-021.4`, `REV-027.1`): ranged, budgeted output of
/// [`Mnemo::thread_read`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ThreadReadResult {
    /// Thread ID read.
    pub thread_id: String,
    /// Total matching turns inside `[from_seq, to_seq]`.
    pub total_turns_in_range: usize,
    /// Number of turns included within `max_bytes`.
    pub returned_turns: usize,
    /// True when turns or content were cut to stay inside `max_bytes`.
    pub truncated: bool,
    /// First omitted `turn_seq` when truncated, for pagination.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_seq: Option<u64>,
    /// Ordered turns returned.
    pub turns: Vec<ThreadReadTurn>,
}

fn cosine_sim_f32(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let fx = f64::from(x);
        let fy = f64::from(y);
        dot += fx * fy;
        na += fx * fx;
        nb += fy * fy;
    }
    let denom = (na * nb).sqrt();
    if denom == 0.0 || !denom.is_finite() {
        0.0
    } else {
        (dot / denom) as f32
    }
}

pub(crate) fn one_line_clipped(s: &str, max_bytes: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    clip_utf8_ellipsis(&flat, max_bytes)
}

pub(crate) fn clip_utf8_ellipsis(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let keep = max_bytes.saturating_sub(3);
    let mut cut = 0usize;
    for (i, _) in s.char_indices() {
        if i > keep {
            break;
        }
        cut = i;
    }
    format!("{}...", &s[..cut])
}

fn build_turn_snippet(
    content: &str,
    query_terms: &[String],
    query_idents: &[String],
    max_bytes: usize,
) -> String {
    let flat: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.len() <= max_bytes {
        return flat;
    }
    // Find earliest byte position matching an exact identifier or query term.
    let mut hit_pos: Option<usize> = None;
    for ident in query_idents {
        if let Some(p) = flat.find(ident.as_str()) {
            hit_pos = Some(hit_pos.map_or(p, |cur| cur.min(p)));
        }
    }
    if hit_pos.is_none() {
        let lower = flat.to_lowercase();
        for qt in query_terms {
            if let Some(p) = lower.find(qt.as_str()) {
                // Map lowercase byte offset defensively via char boundary clamp.
                let approx = p.min(flat.len());
                hit_pos = Some(hit_pos.map_or(approx, |cur| cur.min(approx)));
            }
        }
    }
    let center = hit_pos.unwrap_or(0);
    let half = max_bytes / 3;
    let raw_start = center.saturating_sub(half);
    let mut start = 0usize;
    for (i, _) in flat.char_indices() {
        if i >= raw_start {
            start = i;
            break;
        }
    }
    let mut end = flat.len();
    let max_end = start.saturating_add(max_bytes.saturating_sub(6));
    for (i, _) in flat.char_indices() {
        if i > max_end {
            break;
        }
        end = i;
    }
    if end < start {
        end = start;
    }
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(flat[start..end].trim());
    if end < flat.len() {
        out.push_str("...");
    }
    out
}
