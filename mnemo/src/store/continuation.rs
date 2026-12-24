//! Phase 12.7c: thread continuation (thread_start and its prelude) and commit_deltas.

use super::*;
use crate::memory::{
    KeyedMemory, MNEMO_META_COMMIT_MESSAGE, MNEMO_META_EVENT_DIGEST, MNEMO_META_EVENT_ID,
};

impl Mnemo {
    /// Start a new thread that continues from a previous one
    /// (Phase 12.7c). Writes a thread-link marker record with
    /// `_mnemo.kind = "thread_link"` + `_mnemo.thread = <new_id>` +
    /// `_mnemo.continues = <from_id>`. The marker holds no user
    /// content; its purpose is to let `essence(Thread(new_id))`
    /// discover the continuation chain.
    ///
    /// The render for the new thread pulls the previous thread's
    /// open section items, its `next`, and its last
    /// [`CONTINUATION_TIMELINE_ENTRIES`] timeline entries ahead of
    /// the new thread's own essence — the "new thread, same
    /// experience" path.
    pub fn thread_start(&mut self, new_thread_id: &str, from_thread_id: &str) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        if new_thread_id.is_empty() || from_thread_id.is_empty() {
            return Err(MnemoError::Invalid(
                "thread_start: 'new_thread_id' and 'from_thread_id' must not be empty".into(),
            ));
        }
        if new_thread_id == from_thread_id {
            return Err(MnemoError::Invalid(
                "thread_start: 'new_thread_id' must differ from 'from_thread_id'".into(),
            ));
        }
        // Store a tiny marker record so the continuation chain is
        // queryable from a fresh handle. The sentinel vector passes
        // `put`'s zero-vector guard; default recall skips link records.
        let v = self.sentinel_vector();
        let content = format!("thread link: {new_thread_id} continues from {from_thread_id}");
        let mut m = Memory::new(content, MemoryType::Semantic, v).with_importance(0.1);
        m.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_THREAD_LINK.into()),
        );
        m.metadata.insert(
            MNEMO_META_THREAD.into(),
            Value::String(new_thread_id.to_string()),
        );
        m.metadata.insert(
            MNEMO_META_CONTINUES.into(),
            Value::String(from_thread_id.to_string()),
        );
        let id = self.put(m)?;
        Ok(id)
    }

    /// Phase 12.7c helper: render the predecessor thread's open
    /// items + `next` + last-N timeline entries as a "continued from"
    /// prelude. Used by [`Mnemo::essence`] to carry forward the
    /// prior thread's live state into a fresh thread.
    pub(super) fn render_continuation_prelude(
        &mut self,
        prev_thread: &str,
        max_bytes: usize,
    ) -> Result<String> {
        if max_bytes == 0 {
            return Ok(String::new());
        }
        let entries = self.essence_entries()?;
        let mut open_items: Vec<Memory> = Vec::new();
        let mut next_items: Vec<Memory> = Vec::new();
        let mut timeline_items: Vec<Memory> = Vec::new();
        for e in &entries {
            let m = self.read_memory(e)?;
            if m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str())
                != Some(MNEMO_META_KIND_ESSENCE)
            {
                continue;
            }
            if m.metadata.get(MNEMO_META_THREAD).and_then(|v| v.as_str()) != Some(prev_thread) {
                continue;
            }
            let section = match m
                .metadata
                .get(MNEMO_META_SECTION)
                .and_then(|v| v.as_str())
                .and_then(EssenceSection::parse)
            {
                Some(s) => s,
                None => continue,
            };
            let status = m
                .metadata
                .get(MNEMO_META_STATUS)
                .and_then(|v| v.as_str())
                .unwrap_or(essence_status::OPEN);
            match section {
                EssenceSection::Open if status == essence_status::OPEN => {
                    open_items.push(m);
                }
                EssenceSection::Next if status == essence_status::OPEN => {
                    next_items.push(m);
                }
                EssenceSection::Timeline => timeline_items.push(m),
                _ => {}
            }
        }
        // v0.20.2 (G10): oldest first, ties by id, so the prelude is the
        // same in every render.
        open_items.sort_by_key(|m| (m.created_at, m.id));
        next_items.sort_by_key(|m| (m.created_at, m.id));
        // Newest-first timeline, cap to last N.
        timeline_items.sort_by_key(|m| std::cmp::Reverse((m.created_at, m.id)));
        timeline_items.truncate(CONTINUATION_TIMELINE_ENTRIES);
        // Oldest-first for stable chronological read in the render.
        timeline_items.reverse();

        let mut out = String::new();
        let header = format!("## continued from `{prev_thread}`\n");
        if header.len() > max_bytes {
            return Ok(String::new());
        }
        out.push_str(&header);
        if !open_items.is_empty() {
            let sub = "### open\n";
            if out.len() + sub.len() <= max_bytes {
                out.push_str(sub);
            }
            for m in &open_items {
                let line = format!("- {}\n", m.content);
                if out.len() + line.len() > max_bytes {
                    break;
                }
                out.push_str(&line);
            }
        }
        if !next_items.is_empty() {
            let sub = "### next\n";
            if out.len() + sub.len() <= max_bytes {
                out.push_str(sub);
            }
            for m in &next_items {
                let line = format!("- {}\n", m.content);
                if out.len() + line.len() > max_bytes {
                    break;
                }
                out.push_str(&line);
            }
        }
        if !timeline_items.is_empty() {
            let sub = "### recent milestones\n";
            if out.len() + sub.len() <= max_bytes {
                out.push_str(sub);
            }
            for m in &timeline_items {
                let line = format!("- {}\n", m.content);
                if out.len() + line.len() > max_bytes {
                    break;
                }
                out.push_str(&line);
            }
        }
        if out.len() < max_bytes {
            out.push('\n');
        }
        Ok(out)
    }

    /// Phase 12.7c helper: find the predecessor thread id for
    /// `thread_id` by reading its `_mnemo.kind = "thread_link"`
    /// marker. Returns `None` if the thread has no predecessor
    /// (fresh thread, no `thread_start` call).
    pub(super) fn predecessor_thread(&mut self, thread_id: &str) -> Result<Option<String>> {
        self.ensure_key_caches()?;
        Ok(self
            .layers
            .as_ref()
            .and_then(|l| l.links.get(thread_id))
            .map(|(from, _)| from.clone()))
    }

    /// Look up an already-committed `commit_deltas` event by `event_id` and
    /// return its stored canonical SHA-256 payload digest (`_mnemo.event_digest`).
    ///
    /// Scans `ROW_KIND_THREAD_LINK` rows (where `commit_event` markers live,
    /// avoiding turn/fact decryption) and falls back to full scan on pre-v9 files.
    fn find_commit_event_digest(&mut self, event_id: &str) -> Result<Option<String>> {
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| {
                !e.deleted
                    && e.v9
                        .is_none_or(|r| r.kind == super::records::ROW_KIND_THREAD_LINK)
            })
            .cloned()
            .collect();
        for e in candidates {
            let m = self.read_memory_meta(&e)?;
            if meta_str(&m, MNEMO_META_KIND) != Some(MNEMO_META_KIND_COMMIT_EVENT) {
                continue;
            }
            if meta_str(&m, MNEMO_META_EVENT_ID) == Some(event_id) {
                if let Some(d) = meta_str(&m, MNEMO_META_EVENT_DIGEST) {
                    return Ok(Some(d.to_string()));
                }
            }
        }
        Ok(None)
    }

    /// Return sorted unique keys of fact records committed under `event_id`
    /// that are visible under `vis`, excluding `exclude_key` (v0.28.0,
    /// `REV-034.1`). Private records never leak unless `vis` includes `private`.
    pub fn event_sibling_keys(
        &mut self,
        event_id: &str,
        exclude_key: Option<&str>,
        vis: crate::memory::VisibilitySet,
    ) -> Result<Vec<String>> {
        if event_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == super::records::ROW_KIND_FACT))
            .cloned()
            .collect();
        let mut keys = std::collections::BTreeSet::new();
        for e in candidates {
            let m = self.read_memory_meta(&e)?;
            if !vis.shows(&m) {
                continue;
            }
            if meta_str(&m, MNEMO_META_EVENT_ID) != Some(event_id) {
                continue;
            }
            if let Some(k) = meta_str(&m, MNEMO_META_KEY) {
                if exclude_key != Some(k) {
                    keys.insert(k.to_string());
                }
            }
        }
        Ok(keys.into_iter().collect())
    }

    /// Stamp `_mnemo.event_id`, `_mnemo.commit_message`, and `_mnemo.event_digest`
    /// onto an already-staged record (single flush at the end of `commit_deltas`).
    fn stamp_commit_event_meta(
        &mut self,
        id: &Ulid,
        event_id: Option<&str>,
        commit_message: Option<&str>,
        digest: Option<&str>,
    ) -> Result<()> {
        if event_id.is_none() && commit_message.is_none() {
            return Ok(());
        }
        let mut m = self.get(id)?;
        if let Some(eid) = event_id {
            m.metadata
                .insert(MNEMO_META_EVENT_ID.into(), Value::String(eid.to_string()));
            if let Some(d) = digest {
                m.metadata
                    .insert(MNEMO_META_EVENT_DIGEST.into(), Value::String(d.to_string()));
            }
        }
        if let Some(msg) = commit_message {
            m.metadata.insert(
                MNEMO_META_COMMIT_MESSAGE.into(),
                Value::String(msg.to_string()),
            );
        }
        self.put(m)?;
        Ok(())
    }

    /// Atomic batch write combining 12.1 facts (with full v0.26.0/v0.28.0
    /// provenance & confirmation), 12.7b essence ops, and 12.7a archive turns
    /// in one flush (Phase 12.7c; batch embedding 12.7d; upgraded v0.28.0 for
    /// `REV-034.1` / `REV-036.1`).
    ///
    /// The batch runs in four steps:
    ///
    /// 1. **Structural, provenance & replay checks** on every item: empty keys,
    ///    duplicate non-empty keys within the same batch, caller-reserved
    ///    `_mnemo.*` metadata validation, conflicting `epistemic='hypothesis'`
    ///    with `confirm=true`, `confirmed_by`/`confirmed_via`, `event_id` and
    ///    `commit_message` validation, strict `event_id` replay idempotency vs
    ///    conflicting-payload refusal, `thread_id` for turns, and live essence
    ///    targets.
    /// 2. **One `Embedder::embed` call** for every text that needs a vector.
    /// 3. **Vector checks** (width, non-zero, finite) on supplied and embedded
    ///    vectors alike. If `dry_run` is `true`, returns planned outcomes right
    ///    here with zero disk writes.
    /// 4. **Writes**: facts (with confirmation + event lineage stamps), essence
    ///    ops, archive turns, optional durable `commit_event` marker, then
    ///    exactly one `flush()`.
    pub fn commit_deltas(&mut self, batch: CommitBatch) -> Result<CommitReport> {
        self.commit_deltas_with_preembedded(batch, Vec::new(), Vec::new(), Vec::new(), false)
    }

    /// Execute [`Mnemo::commit_deltas`] with optional externally pre-embedded
    /// vectors (used by async bindings like Node.js so `JsEmbedder` runs
    /// outside handle locks while keeping Step 1 `canonical_commit_digest`
    /// 100% invariant across CLI, MCP, Python, Node `dryRun: true`, and Node
    /// `dryRun: false`, `RB-028.3`).
    pub fn commit_deltas_with_preembedded(
        &mut self,
        batch: CommitBatch,
        mut pre_fact_vectors: Vec<Option<Vec<f32>>>,
        mut pre_essence_vectors: Vec<Option<Vec<f32>>>,
        pre_turn_vectors: Vec<Vec<f32>>,
        has_external_embedder: bool,
    ) -> Result<CommitReport> {
        let CommitBatch {
            mut facts,
            mut essence_ops,
            mut turns,
            thread_id,
            turn_policy,
            event_id,
            commit_message,
            dry_run,
        } = batch;
        if self.read_only && !dry_run {
            return Err(MnemoError::ReadOnly);
        }
        let has_embedder = self.embedder.is_some() || has_external_embedder;
        let in_ctx = |ctx: &str, e: MnemoError| MnemoError::Invalid(format!("{ctx}: {e}"));

        // --- 1. Structural, provenance & event_id checks (reads only) ---
        let event_id = match event_id {
            Some(eid) => {
                let t = eid.trim();
                if t.is_empty() || t.len() > 128 || t.bytes().any(|b| b.is_ascii_control()) {
                    return Err(MnemoError::Invalid(
                        "commit_deltas: 'event_id' must be 1..=128 non-control bytes".into(),
                    ));
                }
                Some(t.to_string())
            }
            None => None,
        };
        let commit_message = match commit_message {
            Some(msg) => {
                let t = msg.trim();
                if t.is_empty() {
                    None
                } else {
                    // RB-028.1: enforce inside-brain privacy policy on commit_message
                    // before storing into `_mnemo.commit_message` or `marker.content`.
                    let clean = self
                        .enforce_text_for_write(t, None)
                        .map_err(|e| in_ctx("commit_deltas: commit_message", e))?;
                    if clean.len() > 512 {
                        return Err(MnemoError::Invalid(format!(
                            "commit_deltas: 'commit_message' must be <= 512 bytes; got {}",
                            clean.len()
                        )));
                    }
                    Some(clean)
                }
            }
            None => None,
        };

        let mut seen_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (i, f) in facts.iter_mut().enumerate() {
            if let Some(k) = &f.key {
                // RB-028.3: trim-check and dedupe trimmed keys in Step 1 so
                // whitespace-only keys never pass Step 1 + Step 2 embedding.
                let trimmed = k.trim();
                if trimmed.is_empty() {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: facts[{i}] key is empty"
                    )));
                }
                if !seen_keys.insert(trimmed.to_string()) {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: duplicate key '{trimmed}' at facts[{i}] within the same batch"
                    )));
                }
                if trimmed.len() != k.len() {
                    f.key = Some(trimmed.to_string());
                }
            }
            super::policy::check_not_policy_record(
                &f.memory,
                f.key.as_deref(),
                &format!("commit_deltas: facts[{i}]"),
            )?;
            // Validate caller-reserved `_mnemo.*` metadata upfront so nothing
            // can fail mid-Step 4 (and raw metadata can never forge confirmed_at/event_id).
            check_caller_reserved(&f.memory.metadata)
                .map_err(|e| in_ctx(&format!("commit_deltas: facts[{i}]"), e))?;
            // v0.28.0 (`REV-036.2`): enforce inside-brain privacy policy and
            // workspace `.mnemoignore` BEFORE Step 2 embedding and on `--dry-run`.
            self.enforce_write_policy(&mut f.memory, None)
                .map_err(|e| in_ctx(&format!("commit_deltas: facts[{i}]"), e))?;
            if let Some(ttl) = f.memory.ttl_secs {
                if ttl <= 0 {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: facts[{i}] ttl_secs must be positive (got {ttl})"
                    )));
                }
            }
            if f.confirm {
                if f.memory
                    .metadata
                    .get(crate::memory::MNEMO_META_EPISTEMIC)
                    .and_then(Value::as_str)
                    == Some("hypothesis")
                {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: facts[{i}] cannot set both epistemic='hypothesis' and confirm=true"
                    )));
                }
                if let Some(by) = &f.confirmed_by {
                    crate::memory::check_caller_key(
                        crate::memory::MNEMO_META_CONFIRMED_BY,
                        &Value::String(by.clone()),
                    )
                    .map_err(|msg| {
                        MnemoError::Invalid(format!("commit_deltas: facts[{i}]: {msg}"))
                    })?;
                }
                if let Some(via) = &f.confirmed_via {
                    crate::memory::check_caller_key(
                        crate::memory::MNEMO_META_CONFIRMED_VIA,
                        &Value::String(via.clone()),
                    )
                    .map_err(|msg| {
                        MnemoError::Invalid(format!("commit_deltas: facts[{i}]: {msg}"))
                    })?;
                }
            }
            if f.memory.vector.is_empty() {
                let has_pre = pre_fact_vectors.get(i).and_then(|o| o.as_ref()).is_some();
                if f.memory.content.is_empty() {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: facts[{i}] has neither a vector nor content to embed"
                    )));
                }
                if !has_pre && !has_embedder {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: facts[{i}] has no vector and no embedder is registered \
                         on this handle; pass a vector or call set_embedder first"
                    )));
                }
            }
        }

        // Canonical payload digest (computed BEFORE Step 2 embedding so retries
        // of text-only batches match identically regardless of float rounding).
        let digest = canonical_commit_digest(
            &facts,
            &essence_ops,
            &turns,
            thread_id.as_deref(),
            turn_policy,
            commit_message.as_deref(),
        );

        // Strict event_id replay idempotency vs conflict refusal (`REV-036.1`).
        if let Some(ref eid) = event_id {
            if let Some(existing_digest) = self.find_commit_event_digest(eid)? {
                if existing_digest == digest {
                    let fact_outcomes = facts
                        .iter()
                        .map(|f| crate::memory::CommitFactOutcome {
                            key: f.key.clone(),
                            id: None,
                            outcome: "unchanged".into(),
                            confirmed: f.confirm,
                        })
                        .collect();
                    return Ok(CommitReport {
                        facts_added: 0,
                        facts_superseded: 0,
                        facts_unchanged: facts.len(),
                        essence_ops_applied: 0,
                        essence_ops_unchanged: essence_ops.len(),
                        turns_added: 0,
                        turns_skipped: turns.len(),
                        turns_truncated: 0,
                        turns_chunked: 0,
                        already_applied: true,
                        dry_run,
                        event_id: Some(eid.clone()),
                        commit_message,
                        event_digest: Some(digest),
                        txn_id: None,
                        fact_outcomes,
                    });
                } else {
                    return Err(MnemoError::Invalid(format!(
                        "commit_deltas: event_id '{eid}' was already committed with a different payload"
                    )));
                }
            }
        }

        let mut removed_in_batch: std::collections::HashSet<u128> =
            std::collections::HashSet::new();
        for (i, op) in essence_ops.iter_mut().enumerate() {
            let ctx = format!("commit_deltas: essence_ops[{i}]");
            if let Some(ref r) = op.refs {
                self.enforce_refs_ignore(r).map_err(|e| in_ctx(&ctx, e))?;
            }
            if let Some(text) = op.text.as_mut() {
                let clean = self
                    .enforce_text_for_write(text, None)
                    .map_err(|e| in_ctx(&ctx, e))?;
                *text = clean;
            }
            match op.kind {
                EssenceOpKind::Add => {
                    if op.scope.is_none() {
                        return Err(MnemoError::Invalid(format!("{ctx} Add missing 'scope'")));
                    }
                    let section = op.section.ok_or_else(|| {
                        MnemoError::Invalid(format!("{ctx} Add missing 'section'"))
                    })?;
                    let text = op
                        .text
                        .as_deref()
                        .ok_or_else(|| MnemoError::Invalid(format!("{ctx} Add missing 'text'")))?;
                    Self::check_essence_add(section, text).map_err(|e| in_ctx(&ctx, e))?;
                }
                EssenceOpKind::AppendTimeline => {
                    if op.scope.is_none() {
                        return Err(MnemoError::Invalid(format!(
                            "{ctx} AppendTimeline missing 'scope'"
                        )));
                    }
                    let text = op.text.as_deref().ok_or_else(|| {
                        MnemoError::Invalid(format!("{ctx} AppendTimeline missing 'text'"))
                    })?;
                    Self::check_essence_append(text).map_err(|e| in_ctx(&ctx, e))?;
                }
                EssenceOpKind::Update | EssenceOpKind::Resolve | EssenceOpKind::Remove => {
                    let id = op
                        .id
                        .ok_or_else(|| MnemoError::Invalid(format!("{ctx} needs 'id'")))?;
                    if removed_in_batch.contains(&id.0) {
                        return Err(MnemoError::Invalid(format!(
                            "{ctx}: record {id} is removed earlier in this batch"
                        )));
                    }
                    let existing = self.load_essence_record(&id).map_err(|e| in_ctx(&ctx, e))?;
                    let section = self.section_of(&existing).map_err(|e| in_ctx(&ctx, e))?;
                    match op.kind {
                        EssenceOpKind::Update => {
                            let text = op.text.as_deref().ok_or_else(|| {
                                MnemoError::Invalid(format!("{ctx} Update needs 'text'"))
                            })?;
                            if section == EssenceSection::Timeline {
                                return Err(MnemoError::Invalid(format!(
                                    "{ctx}: timeline entries are append-only"
                                )));
                            }
                            if text.is_empty() || text.len() > section.item_max_bytes() {
                                return Err(MnemoError::Invalid(format!(
                                    "{ctx}: '{}' items must be 1..={} bytes; got {}",
                                    section.as_str(),
                                    section.item_max_bytes(),
                                    text.len()
                                )));
                            }
                        }
                        EssenceOpKind::Resolve => {
                            if !section.has_status_lifecycle() {
                                return Err(MnemoError::Invalid(format!(
                                    "{ctx}: '{}' section has no status lifecycle",
                                    section.as_str()
                                )));
                            }
                        }
                        _ => {
                            removed_in_batch.insert(id.0);
                        }
                    }
                }
            }
        }
        if !turns.is_empty() && thread_id.is_none() {
            return Err(MnemoError::Invalid(
                "commit_deltas: 'turns' non-empty but 'thread_id' missing".into(),
            ));
        }
        for (i, t) in turns.iter_mut().enumerate() {
            let clean = self
                .enforce_text_for_write(&t.content, None)
                .map_err(|e| in_ctx(&format!("commit_deltas: turns[{i}]"), e))?;
            t.content = clean;
        }
        let archive_turns = !turns.is_empty() && !matches!(turn_policy, TurnPolicy::Drop);
        if archive_turns && self.embed_turns && !has_embedder {
            return Err(MnemoError::Invalid(
                "commit_deltas: archiving 'turns' needs an embedder registered on this handle; \
                 call set_embedder first or use turn_policy Drop"
                    .into(),
            ));
        }
        let plan = match (&thread_id, archive_turns) {
            (Some(t), true) => Some(self.plan_ingest(t, &turns)?),
            _ => None,
        };

        // --- 2. One batched embed -----------------------------------
        // Pre-embedded vectors (from async bindings) bypass in-handle embedding
        // so `JsEmbedder` never runs under `inner.lock()` and `SharedMnemo` works
        // identically for facts, essence_ops, and turns (`RB-028.3`).
        let has_pre_fact: Vec<bool> = (0..facts.len())
            .map(|i| pre_fact_vectors.get(i).and_then(|o| o.as_ref()).is_some())
            .collect();
        // RB-035.3: v9 non-float handles store essence rows vectorless on the
        // shared sentinel slot, so skip embedding essence texts here; and skip
        // turn embedding whenever `self.embed_turns` is `false`.
        let skip_essence_embed = self.is_v9() && !self.float_vectors();
        let embeds_essence_here: Vec<bool> = essence_ops
            .iter()
            .enumerate()
            .map(|(i, op)| {
                !skip_essence_embed
                    && pre_essence_vectors
                        .get(i)
                        .and_then(|o| o.as_ref())
                        .is_none()
                    && self.embedder.is_some()
                    && matches!(op.kind, EssenceOpKind::Add | EssenceOpKind::AppendTimeline)
            })
            .collect();
        let use_pre_turns = self.embed_turns && !pre_turn_vectors.is_empty();
        let need_turn_embed_here = self.embed_turns
            && !use_pre_turns
            && !dry_run
            && plan.as_ref().is_some_and(|p| !p.texts().is_empty());

        let (vectors, n_texts) = {
            let mut texts: Vec<&str> = Vec::new();
            for (i, f) in facts.iter().enumerate() {
                if f.memory.vector.is_empty() && !has_pre_fact[i] {
                    texts.push(f.memory.content.as_str());
                }
            }
            for (i, op) in essence_ops.iter().enumerate() {
                if embeds_essence_here[i] {
                    texts.push(op.text.as_deref().expect("checked in step 1"));
                }
            }
            if need_turn_embed_here {
                if let Some(p) = &plan {
                    texts.extend(p.texts());
                }
            }
            let vectors = match (texts.is_empty(), self.embedder.as_ref()) {
                (true, _) => Vec::new(),
                (false, Some(e)) => e.embed(&texts)?,
                (false, None) => {
                    return Err(MnemoError::Invalid(
                        "commit_deltas: missing pre-embedded vectors and no embedder is registered on this handle".into(),
                    ));
                }
            };
            (vectors, texts.len())
        };

        // --- 3. Vector checks ---------------------------------------
        self.check_vectors("commit_deltas", &vectors, n_texts)?;
        let mut vectors = vectors.into_iter();
        for (i, f) in facts.iter_mut().enumerate() {
            if f.memory.vector.is_empty() {
                if let Some(pv) = pre_fact_vectors.get_mut(i).and_then(Option::take) {
                    f.memory.vector = pv;
                } else {
                    f.memory.vector = vectors.next().expect("one vector per text");
                }
            }
            let v = &f.memory.vector;
            if v.len() != self.dimensions {
                return Err(MnemoError::Invalid(format!(
                    "commit_deltas: facts[{i}] vector has {} dims; this file is {}",
                    v.len(),
                    self.dimensions
                )));
            }
            let ctx = format!("commit_deltas: facts[{i}]");
            self.check_vector(&ctx, v)?;
            // RB-027.1 parity: pre-stamp `_mnemo.epistemic = "fact"` before
            // keyed equality checks / remember_keyed whenever `confirm=true`.
            if f.confirm {
                f.memory.metadata.insert(
                    crate::memory::MNEMO_META_EPISTEMIC.into(),
                    Value::String("fact".into()),
                );
            }
        }
        let mut essence_vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(essence_ops.len());
        for (i, _op) in essence_ops.iter().enumerate() {
            if let Some(pv) = pre_essence_vectors.get_mut(i).and_then(Option::take) {
                self.check_vector(&format!("commit_deltas: essence_ops[{i}]"), &pv)?;
                essence_vectors.push(Some(pv));
            } else if embeds_essence_here[i] {
                essence_vectors.push(Some(vectors.next().expect("one vector per text")));
            } else {
                essence_vectors.push(None);
            }
        }
        let turn_vectors: Vec<Vec<f32>> = if !self.embed_turns {
            Vec::new()
        } else if use_pre_turns {
            if let Some(ref p) = plan {
                self.check_vectors("commit_deltas", &pre_turn_vectors, p.text_count())?;
            }
            pre_turn_vectors
        } else {
            vectors.collect()
        };

        // --- 3b. Dry-run short-circuit (zero disk writes) -----------
        if dry_run {
            self.ensure_key_caches()?;
            let rounded = self.is_v9();
            let mut report = CommitReport {
                dry_run: true,
                event_id,
                commit_message,
                event_digest: Some(digest),
                ..Default::default()
            };
            for f in &facts {
                match &f.key {
                    Some(k) => {
                        let slot = Self::key_slot_for(&f.memory, k);
                        let existing_id = self
                            .key_index
                            .as_ref()
                            .and_then(|ki| ki.get(&slot).copied());
                        if let Some(eid_u128) = existing_id {
                            let existing_ulid = Ulid(eid_u128);
                            let live = self.get(&existing_ulid)?;
                            let identical =
                                Self::is_identical_keyed_write(&f.memory, &live, rounded);
                            let already_confirmed = live
                                .metadata
                                .get(crate::memory::MNEMO_META_CONFIRMED_AT)
                                .is_some();
                            if identical && (!f.confirm || already_confirmed) {
                                report.facts_unchanged += 1;
                                report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                                    key: Some(k.clone()),
                                    id: Some(existing_ulid.to_string()),
                                    outcome: "unchanged".into(),
                                    confirmed: already_confirmed,
                                });
                            } else {
                                report.facts_superseded += 1;
                                report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                                    key: Some(k.clone()),
                                    id: Some(existing_ulid.to_string()),
                                    outcome: "superseded".into(),
                                    confirmed: f.confirm,
                                });
                            }
                        } else {
                            report.facts_added += 1;
                            report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                                key: Some(k.clone()),
                                id: None,
                                outcome: "added".into(),
                                confirmed: f.confirm,
                            });
                        }
                    }
                    None => {
                        report.facts_added += 1;
                        report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                            key: None,
                            id: None,
                            outcome: "added".into(),
                            confirmed: f.confirm,
                        });
                    }
                }
            }
            for op in &essence_ops {
                match op.kind {
                    EssenceOpKind::Resolve => {
                        let id = op.id.as_ref().expect("checked in step 1");
                        let existing = self.load_essence_record(id)?;
                        if meta_str(&existing, MNEMO_META_STATUS) == Some(essence_status::RESOLVED)
                        {
                            report.essence_ops_unchanged += 1;
                        } else {
                            report.essence_ops_applied += 1;
                        }
                    }
                    EssenceOpKind::Update => {
                        let id = op.id.as_ref().expect("checked in step 1");
                        let existing = self.load_essence_record(id)?;
                        let same_text = op.text.as_deref() == Some(existing.content.as_str());
                        let existing_refs: Option<Vec<String>> = existing
                            .metadata
                            .get(MNEMO_META_REFS)
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            });
                        let same_refs = op.refs.is_none() || op.refs == existing_refs;
                        if same_text && same_refs {
                            report.essence_ops_unchanged += 1;
                        } else {
                            report.essence_ops_applied += 1;
                        }
                    }
                    EssenceOpKind::Add | EssenceOpKind::AppendTimeline | EssenceOpKind::Remove => {
                        report.essence_ops_applied += 1;
                    }
                }
            }
            if let Some(p) = &plan {
                report.turns_added = p.texts().len();
                report.turns_skipped = turns
                    .len()
                    .saturating_sub(report.turns_added.min(turns.len()));
            } else if !turns.is_empty() && matches!(turn_policy, TurnPolicy::Drop) {
                report.turns_skipped = turns.len();
            }
            return Ok(report);
        }

        // --- 4. Writes ----------------------------------------------
        let mut report = CommitReport {
            event_id: event_id.clone(),
            commit_message: commit_message.clone(),
            event_digest: event_id.as_ref().map(|_| digest.clone()),
            ..Default::default()
        };

        for f in facts {
            let confirm = f.confirm;
            let confirmed_by = f.confirmed_by;
            let confirmed_via = f.confirmed_via;
            let confirm_refs: Vec<String> = f
                .memory
                .metadata
                .get(MNEMO_META_REFS)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            match f.key {
                Some(k) => {
                    let (id, outcome) = self.remember_keyed(f.memory, &k)?;
                    let final_confirmed;
                    let mut effective_outcome = outcome;
                    if confirm {
                        let current = self.get(&id)?;
                        let already_confirmed = current
                            .metadata
                            .get(crate::memory::MNEMO_META_CONFIRMED_AT)
                            .is_some();
                        if outcome == WriteOutcome::Unchanged && already_confirmed {
                            // RB-027.1: preserve WriteOutcome::Unchanged and
                            // historical `_mnemo.confirmed_at`.
                            final_confirmed = true;
                        } else {
                            let mut opts = match confirmed_via {
                                Some(via) => crate::ConfirmOpts::via(via),
                                None => crate::ConfirmOpts::default(),
                            };
                            if !confirm_refs.is_empty() {
                                opts = opts.refs(confirm_refs);
                            }
                            if let Some(actor) = confirmed_by {
                                opts = opts.by(actor);
                            }
                            self.confirm_memory(&id.to_string(), opts)?;
                            final_confirmed = true;
                            if outcome == WriteOutcome::Unchanged {
                                effective_outcome = WriteOutcome::Updated;
                            }
                        }
                    } else {
                        final_confirmed = self.get(&id).ok().is_some_and(|m| {
                            m.metadata
                                .contains_key(crate::memory::MNEMO_META_CONFIRMED_AT)
                        });
                    }
                    if effective_outcome != WriteOutcome::Unchanged {
                        self.stamp_commit_event_meta(
                            &id,
                            event_id.as_deref(),
                            commit_message.as_deref(),
                            Some(&digest),
                        )?;
                    }
                    let outcome_str = match effective_outcome {
                        WriteOutcome::Added => {
                            report.facts_added += 1;
                            "added"
                        }
                        WriteOutcome::Superseded | WriteOutcome::Updated => {
                            report.facts_superseded += 1;
                            "superseded"
                        }
                        WriteOutcome::Unchanged => {
                            report.facts_unchanged += 1;
                            "unchanged"
                        }
                    };
                    report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                        key: Some(k),
                        id: Some(id.to_string()),
                        outcome: outcome_str.into(),
                        confirmed: final_confirmed,
                    });
                }
                None => {
                    let id = self.remember(f.memory)?;
                    if confirm {
                        let mut opts = match confirmed_via {
                            Some(via) => crate::ConfirmOpts::via(via),
                            None => crate::ConfirmOpts::default(),
                        };
                        if !confirm_refs.is_empty() {
                            opts = opts.refs(confirm_refs);
                        }
                        if let Some(actor) = confirmed_by {
                            opts = opts.by(actor);
                        }
                        self.confirm_memory(&id.to_string(), opts)?;
                    }
                    self.stamp_commit_event_meta(
                        &id,
                        event_id.as_deref(),
                        commit_message.as_deref(),
                        Some(&digest),
                    )?;
                    report.facts_added += 1;
                    report.fact_outcomes.push(crate::memory::CommitFactOutcome {
                        key: None,
                        id: Some(id.to_string()),
                        outcome: "added".into(),
                        confirmed: confirm,
                    });
                }
            }
        }

        for (op, vector) in essence_ops.into_iter().zip(essence_vectors) {
            let (outcome, affected_id) = match op.kind {
                EssenceOpKind::Add => {
                    let id = self.essence_add_with(
                        op.scope.expect("checked in step 1"),
                        op.section.expect("checked in step 1"),
                        op.text.as_deref().expect("checked in step 1"),
                        op.refs,
                        vector,
                    )?;
                    (WriteOutcome::Added, Some(id))
                }
                EssenceOpKind::AppendTimeline => {
                    let id = self.essence_append_with(
                        op.scope.expect("checked in step 1"),
                        op.text.as_deref().expect("checked in step 1"),
                        op.refs,
                        vector,
                    )?;
                    (WriteOutcome::Added, Some(id))
                }
                EssenceOpKind::Update => {
                    let id = op.id.expect("checked in step 1");
                    let o = self.essence_update(
                        &id,
                        op.text.as_deref().expect("checked in step 1"),
                        op.refs,
                    )?;
                    (o, (o != WriteOutcome::Unchanged).then_some(id))
                }
                EssenceOpKind::Resolve => {
                    let id = op.id.expect("checked in step 1");
                    let o = self.essence_resolve(&id)?;
                    (o, (o != WriteOutcome::Unchanged).then_some(id))
                }
                EssenceOpKind::Remove => {
                    self.essence_remove(op.id.as_ref().expect("checked in step 1"))?;
                    (WriteOutcome::Updated, None)
                }
            };
            if let Some(id) = affected_id {
                self.stamp_commit_event_meta(
                    &id,
                    event_id.as_deref(),
                    commit_message.as_deref(),
                    Some(&digest),
                )?;
            }
            match outcome {
                WriteOutcome::Unchanged => report.essence_ops_unchanged += 1,
                _ => report.essence_ops_applied += 1,
            }
        }

        if let (Some(plan), Some(t)) = (plan, thread_id.as_deref()) {
            let ttl = match turn_policy {
                TurnPolicy::ExpireAfter(secs) => Some(secs),
                _ => None,
            };
            let r = self.apply_ingest(t, plan, turn_vectors, ttl)?;
            report.turns_added += r.added_records;
            report.turns_skipped += r.skipped_existing_turns;
            report.turns_truncated += r.truncated_turns;
            report.turns_chunked += r.chunked_turns;
        }

        // Write durable `commit_event` marker when `event_id` is supplied so
        // strict replay idempotency and conflict detection work across every
        // batch shape (facts, unchanged facts, essence-only, turns-only).
        if let Some(ref eid) = event_id {
            let v = self.sentinel_vector();
            let content = match commit_message.as_deref() {
                Some(msg) => format!("commit event {eid}: {msg}"),
                None => format!("commit event {eid}"),
            };
            let mut marker = Memory::new(content, MemoryType::Semantic, v)
                .with_scope(Scope::Shared)
                .with_importance(0.1);
            marker.metadata.insert(
                MNEMO_META_KIND.into(),
                Value::String(MNEMO_META_KIND_COMMIT_EVENT.into()),
            );
            marker
                .metadata
                .insert(MNEMO_META_EVENT_ID.into(), Value::String(eid.clone()));
            marker
                .metadata
                .insert(MNEMO_META_EVENT_DIGEST.into(), Value::String(digest));
            if let Some(ref msg) = commit_message {
                marker
                    .metadata
                    .insert(MNEMO_META_COMMIT_MESSAGE.into(), Value::String(msg.clone()));
            }
            self.put(marker)?;
        }

        self.flush()?;
        report.txn_id = self.manifest.iter().map(|s| s.txn_id).max();
        Ok(report)
    }
}

/// Deterministic canonical JSON value writer (sorted object keys) for SHA-256
/// payload digests (`REV-036.1`).
fn write_canonical_value(out: &mut String, v: &Value) {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.push_str(&serde_json::to_string(v).unwrap_or_default());
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_canonical_value(out, &map[k]);
            }
            out.push('}');
        }
    }
}

/// Compute a canonical lowercase 64-char hex SHA-256 digest of a `CommitBatch`
/// payload (excluding volatile IDs, timestamps, and engine-only `_mnemo.*` keys).
fn canonical_commit_digest(
    facts: &[KeyedMemory],
    essence_ops: &[EssenceOp],
    turns: &[ThreadTurn],
    thread_id: Option<&str>,
    turn_policy: TurnPolicy,
    commit_message: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};

    let mut canonical = String::new();
    canonical.push_str("v1|msg=");
    if let Some(m) = commit_message {
        canonical.push_str(&serde_json::to_string(m).unwrap_or_default());
    }
    canonical.push_str("|thread=");
    if let Some(t) = thread_id {
        canonical.push_str(&serde_json::to_string(t).unwrap_or_default());
    }
    canonical.push_str("|policy=");
    match turn_policy {
        TurnPolicy::Archive => canonical.push_str("archive"),
        TurnPolicy::Drop => canonical.push_str("drop"),
        TurnPolicy::ExpireAfter(s) => canonical.push_str(&format!("expire_after:{s}")),
    }
    canonical.push_str("|facts=[");
    for (i, f) in facts.iter().enumerate() {
        if i > 0 {
            canonical.push(',');
        }
        canonical.push('{');
        canonical.push_str("key:");
        canonical.push_str(
            &f.key
                .as_deref()
                .map(|k| serde_json::to_string(k).unwrap_or_default())
                .unwrap_or_else(|| "null".into()),
        );
        canonical.push_str(",content:");
        canonical.push_str(&serde_json::to_string(&f.memory.content).unwrap_or_default());
        canonical.push_str(",type:");
        canonical.push_str(f.memory.memory_type.as_str());
        canonical.push_str(&format!(",imp:{}", f.memory.importance.to_bits()));
        canonical.push_str(",agent:");
        canonical.push_str(&serde_json::to_string(&f.memory.agent_id).unwrap_or_default());
        canonical.push_str(",session:");
        canonical.push_str(
            &f.memory
                .session_id
                .as_deref()
                .map(|s| serde_json::to_string(s).unwrap_or_default())
                .unwrap_or_else(|| "null".into()),
        );
        canonical.push_str(",scope:");
        canonical.push_str(match f.memory.scope {
            Scope::Private => "private",
            Scope::Shared => "shared",
        });
        canonical.push_str(&format!(",ttl:{:?}", f.memory.ttl_secs));
        canonical.push_str(&format!(",confirm:{}", f.confirm));
        canonical.push_str(",confirmed_by:");
        canonical.push_str(
            &f.confirmed_by
                .as_deref()
                .map(|s| serde_json::to_string(s).unwrap_or_default())
                .unwrap_or_else(|| "null".into()),
        );
        canonical.push_str(",confirmed_via:");
        canonical.push_str(
            &f.confirmed_via
                .as_deref()
                .map(|s| serde_json::to_string(s).unwrap_or_default())
                .unwrap_or_else(|| "null".into()),
        );
        canonical.push_str(",vec:[");
        for (vi, x) in f.memory.vector.iter().enumerate() {
            if vi > 0 {
                canonical.push(',');
            }
            canonical.push_str(&x.to_bits().to_string());
        }
        canonical.push_str("],meta:{");
        let mut meta_keys: Vec<&String> = f
            .memory
            .metadata
            .keys()
            .filter(|k| !k.starts_with(crate::memory::MNEMO_META_NS) || is_caller_key(k))
            .collect();
        meta_keys.sort();
        for (mi, k) in meta_keys.into_iter().enumerate() {
            if mi > 0 {
                canonical.push(',');
            }
            canonical.push_str(&serde_json::to_string(k).unwrap_or_default());
            canonical.push(':');
            write_canonical_value(&mut canonical, &f.memory.metadata[k]);
        }
        canonical.push_str("}}");
    }
    canonical.push_str("]|essence=[");
    for (i, op) in essence_ops.iter().enumerate() {
        if i > 0 {
            canonical.push(',');
        }
        canonical.push_str(&format!(
            "{{kind:{:?},scope:{:?},section:{:?},id:{:?},text:{:?},refs:{:?}}}",
            op.kind,
            op.scope,
            op.section.map(|s| s.as_str()),
            op.id.map(|u| u.to_string()),
            op.text,
            op.refs
        ));
    }
    canonical.push_str("]|turns=[");
    for (i, t) in turns.iter().enumerate() {
        if i > 0 {
            canonical.push(',');
        }
        canonical.push_str(&format!(
            "{{id:{},role:{},content:{},ts:{:?}}}",
            serde_json::to_string(&t.turn_id).unwrap_or_default(),
            serde_json::to_string(&t.role).unwrap_or_default(),
            serde_json::to_string(&t.content).unwrap_or_default(),
            t.timestamp
        ));
    }
    canonical.push(']');

    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let hash = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}
