//! v0.26.0 (`spec.v0260` rev 2, `REV-031.3`, `REV-031.4`):
//! Store-level explicit confirmation primitives (`confirm_memory`,
//! `confirm_from_commit`), unconfirmed live-fact counting, and repo-aware
//! epistemic classification.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::findings::FindingFilter;
use super::records::{ROW_HAS_TTL, ROW_KIND_ESSENCE, ROW_KIND_FACT, ROW_KIND_TURN, ROW_SUPERSEDED};
use super::{KeySlot, Mnemo, RecallRequest};
use crate::error::{MnemoError, Result};
use crate::memory::{
    finding_status, is_tombstone, local_repo_file_ref, now_secs, visibility_of, Memory, MemoryType,
    Scope, VisibilitySet, CONFIRMED_VIA_VALUES, MNEMO_META_AUTHOR, MNEMO_META_CATEGORY,
    MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA,
    MNEMO_META_EPISTEMIC, MNEMO_META_INVALID_AT, MNEMO_META_KEY, MNEMO_META_KIND,
    MNEMO_META_KIND_ESSENCE, MNEMO_META_KIND_TURN, MNEMO_META_LINKS, MNEMO_META_MARKERS_ONLY,
    MNEMO_META_REFS, MNEMO_META_SECTION, MNEMO_META_SHA256, MNEMO_META_STATUS,
    MNEMO_META_SUPERSEDED_BY, MNEMO_META_THREAD, MNEMO_META_UPDATED_AT,
};
use crate::provenance::{
    classify_memory, is_confirmed_active, normalize_ref, parse_commit_trailers, parse_date_ymd,
    ref_matches_file, ref_matches_prefix, ref_matches_target, BriefOptions, BriefReport,
    ConfirmOpts, ConsolidationActivity, EpistemicState, WhyEntry, WhyOpenQuestion, WhyOptions,
    WhyRelatedFinding, WhyRelatedTask, WhyReport, WHY_CONFIDENCE_THRESHOLD,
};
use crate::redact;

impl Mnemo {
    /// Crate-internal alias for [`Self::resolve_live_id_or_key`], shared with `store/pinned.rs`.
    pub(super) fn resolve_live_id_or_key_pub(&mut self, id_or_key: &str) -> Result<usize> {
        self.resolve_live_id_or_key(id_or_key)
    }

    /// Resolve `id_or_key` to a live (non-deleted) catalog index: first by
    /// ULID, then by live key (default agent slot -> shared slot -> unique
    /// private slot across all agents).
    fn resolve_live_id_or_key(&mut self, id_or_key: &str) -> Result<usize> {
        let trimmed = id_or_key.trim();
        if trimmed.is_empty() {
            return Err(MnemoError::Invalid(
                "confirm: id_or_key must not be empty".into(),
            ));
        }
        if let Ok(ulid) = Ulid::from_string(trimmed) {
            let idx = self
                .index
                .get(ulid.0, &self.catalog)
                .ok_or_else(|| MnemoError::NotFound(trimmed.to_string()))?;
            if self.catalog[idx].deleted {
                return Err(MnemoError::NotFound(trimmed.to_string()));
            }
            return Ok(idx);
        }

        self.ensure_key_caches()?;
        let default_owner = self
            .default_agent()?
            .unwrap_or_else(|| "default".to_string());
        let key_index = self.key_index.as_ref().expect("key caches initialized");

        let mut resolved_u: Option<u128> = None;
        for candidate in [
            KeySlot {
                scope_owner: Some(default_owner),
                key: trimmed.to_string(),
            },
            KeySlot {
                scope_owner: Some("default".to_string()),
                key: trimmed.to_string(),
            },
            KeySlot {
                scope_owner: None,
                key: trimmed.to_string(),
            },
        ] {
            if let Some(&id_u) = key_index.get(&candidate) {
                resolved_u = Some(id_u);
                break;
            }
        }
        if resolved_u.is_none() {
            let matches: Vec<u128> = key_index
                .iter()
                .filter(|(slot, _)| slot.key == trimmed)
                .map(|(_, &id_u)| id_u)
                .collect();
            match matches.len() {
                0 => return Err(MnemoError::NotFound(trimmed.to_string())),
                1 => resolved_u = Some(matches[0]),
                n => {
                    return Err(MnemoError::Invalid(format!(
                        "key '{trimmed}' matches {n} live slots across different agents; pass the record ULID"
                    )));
                }
            }
        }

        let id_u = resolved_u.ok_or_else(|| MnemoError::NotFound(trimmed.to_string()))?;
        let idx = self
            .index
            .get(id_u, &self.catalog)
            .ok_or_else(|| MnemoError::NotFound(trimmed.to_string()))?;
        if self.catalog[idx].deleted {
            return Err(MnemoError::NotFound(trimmed.to_string()));
        }
        Ok(idx)
    }

    /// Promote a live `[Unconfirmed]` or `[Hypothesis]` fact record (by ULID or
    /// live key) to a confirmed `[Fact]` (`spec.v0260` rev 2, `REV-031.3`).
    ///
    /// Refuses tombstones, already-superseded records, and non-fact system
    /// records (`turn`, `task`, `finding`, `message`, `claim`, `essence`,
    /// `presence`, `thread_link`). Merges optional `refs` (deduped) and stamps
    /// CRDT `_mnemo.hlc` / `_mnemo.ver` via `put`.
    pub fn confirm_memory(&mut self, id_or_key: &str, opts: ConfirmOpts) -> Result<Memory> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let (existing, merged_refs, refs_changed, actor, via) =
            self.validate_confirm_target(id_or_key, &opts)?;

        let already_confirmed = existing
            .metadata
            .get(MNEMO_META_EPISTEMIC)
            .and_then(Value::as_str)
            == Some("fact")
            && existing.metadata.contains_key(MNEMO_META_CONFIRMED_AT);

        // RB-026.1: strict idempotency — re-confirming an already-confirmed
        // record with no new refs is a pure no-op (zero put(), zero HLC/clock
        // advance, historical `_mnemo.confirmed_at` preserved verbatim).
        if already_confirmed && !refs_changed {
            return Ok(existing);
        }

        let now = now_secs();
        let mut cand = existing.clone();
        cand.metadata
            .insert(MNEMO_META_EPISTEMIC.into(), Value::String("fact".into()));
        if !already_confirmed {
            cand.metadata
                .insert(MNEMO_META_CONFIRMED_AT.into(), Value::Number(now.into()));
            cand.metadata
                .insert(MNEMO_META_CONFIRMED_BY.into(), Value::String(actor));
            cand.metadata
                .insert(MNEMO_META_CONFIRMED_VIA.into(), Value::String(via));
        }
        cand.metadata
            .insert(MNEMO_META_UPDATED_AT.into(), Value::Number(now.into()));
        if !merged_refs.is_empty() {
            cand.metadata.insert(
                MNEMO_META_REFS.into(),
                Value::Array(merged_refs.into_iter().map(Value::String).collect()),
            );
        }
        cand.id = existing.id;
        cand.created_at = existing.created_at;

        self.put(cand)?;
        self.get(&existing.id)
    }

    /// Read-only validation of a single confirmation target (`RB-026.1`):
    /// shared by `confirm_memory` and `confirm_from_commit`'s atomic pre-check.
    fn validate_confirm_target(
        &mut self,
        id_or_key: &str,
        opts: &ConfirmOpts,
    ) -> Result<(Memory, Vec<String>, bool, String, String)> {
        let via = if opts.confirmed_via.trim().is_empty() {
            "cli"
        } else {
            opts.confirmed_via.trim()
        };
        if !CONFIRMED_VIA_VALUES.contains(&via) {
            return Err(MnemoError::Invalid(format!(
                "invalid confirmed_via '{via}': expected one of {}",
                CONFIRMED_VIA_VALUES.join(", ")
            )));
        }

        let idx = self.resolve_live_id_or_key(id_or_key)?;
        let entry = self.catalog[idx].clone();
        let existing = self.read_memory(&entry)?;
        super::policy::check_not_policy_record(&existing, None, "confirm")?;
        check_epistemic_target(&existing)?;
        self.enforce_refs_ignore(&opts.refs)?;

        // Merge existing refs + new refs (deduped, order-preserving).
        let existing_refs: Vec<String> = existing
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let mut merged_refs = existing_refs.clone();
        for raw_ref in &opts.refs {
            let r = raw_ref.trim();
            if r.is_empty() || r.len() > 512 {
                return Err(MnemoError::Invalid(format!(
                    "invalid --ref '{raw_ref}': must be 1..=512 bytes"
                )));
            }
            if !merged_refs.iter().any(|e| e == r) {
                merged_refs.push(r.to_string());
            }
        }
        if merged_refs.len() > 64 {
            return Err(MnemoError::Invalid(
                "cannot attach more than 64 refs to one memory".into(),
            ));
        }
        let refs_changed = merged_refs != existing_refs;

        let actor = opts
            .confirmed_by
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| self.author.clone())
            .unwrap_or_else(|| "user".to_string());
        if actor.len() > 128 {
            return Err(MnemoError::Invalid(
                "confirmed_by actor must be <= 128 bytes".into(),
            ));
        }

        Ok((existing, merged_refs, refs_changed, actor, via.to_string()))
    }

    /// Strictly opt-in trailer-based git-commit promotion (`REV-031.4`):
    /// inspects `commit_sha`'s commit message for explicit `Mnemo-Ref: <key|id>`
    /// trailers and promotes ONLY those named records with
    /// `confirmed_via = "git-commit"` and `ref = "git:<short_sha>"`.
    ///
    /// Never promotes records implicitly from diff file paths.
    pub fn confirm_from_commit(
        &mut self,
        repo_root: &Path,
        commit_sha: &str,
        actor: Option<&str>,
    ) -> Result<Vec<Memory>> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let rev = commit_sha.trim();
        if rev.is_empty() || rev.starts_with('-') {
            return Err(MnemoError::Invalid(format!(
                "invalid commit revision '{commit_sha}'"
            )));
        }

        let rev_out = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args([
                "rev-parse",
                "--verify",
                "--short",
                &format!("{rev}^{{commit}}"),
            ])
            .output()
            .map_err(|e| MnemoError::Invalid(format!("failed to run git rev-parse: {e}")))?;
        if !rev_out.status.success() {
            let err = String::from_utf8_lossy(&rev_out.stderr).trim().to_string();
            return Err(MnemoError::Invalid(format!(
                "commit '{rev}' not found in {}: {err}",
                repo_root.display()
            )));
        }
        let short_sha = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();
        if short_sha.is_empty() {
            return Err(MnemoError::Invalid(format!(
                "failed to resolve short SHA for '{rev}'"
            )));
        }

        let msg_out = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["show", "-s", "--format=%B", &short_sha])
            .output()
            .map_err(|e| MnemoError::Invalid(format!("failed to run git show: {e}")))?;
        if !msg_out.status.success() {
            let err = String::from_utf8_lossy(&msg_out.stderr).trim().to_string();
            return Err(MnemoError::Invalid(format!(
                "failed to read commit message for '{short_sha}': {err}"
            )));
        }
        let message = String::from_utf8_lossy(&msg_out.stdout);
        let refs_in_commit = parse_commit_trailers(&message);
        if refs_in_commit.is_empty() {
            return Ok(Vec::new());
        }

        let effective_actor = match actor.map(str::trim).filter(|s| !s.is_empty()) {
            Some(a) => Some(a.to_string()),
            None => Command::new("git")
                .arg("-C")
                .arg(repo_root)
                .args(["show", "-s", "--format=%an", &short_sha])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty()),
        };

        let git_ref = format!("git:{short_sha}");
        // RB-026.1: pre-validate ALL targets before mutating any record so a
        // multi-trailer commit is atomic if any trailer is missing or invalid.
        for target in &refs_in_commit {
            let mut opts = ConfirmOpts::via("git-commit").refs(vec![git_ref.clone()]);
            if let Some(ref a) = effective_actor {
                opts = opts.by(a.clone());
            }
            self.validate_confirm_target(target, &opts)?;
        }

        let mut promoted = Vec::with_capacity(refs_in_commit.len());
        for target in refs_in_commit {
            let mut opts = ConfirmOpts::via("git-commit").refs(vec![git_ref.clone()]);
            if let Some(ref a) = effective_actor {
                opts = opts.by(a.clone());
            }
            promoted.push(self.confirm_memory(&target, opts)?);
        }
        Ok(promoted)
    }

    /// Count live non-system fact records visible under `visibility` that are
    /// NOT currently confirmed active `[Fact]` records (used for the actionable
    /// empty hint on `recall --confirmed`, `REV-031.3`).
    pub fn count_unconfirmed_live_facts(&mut self, visibility: VisibilitySet) -> Result<usize> {
        let now = now_secs();
        let entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| {
                    r.kind == ROW_KIND_FACT
                        && (r.flags & ROW_SUPERSEDED == 0)
                        && (r.flags & ROW_HAS_TTL == 0 || now < r.expires_at)
                })
            })
            .cloned()
            .collect();
        let mut count = 0usize;
        for e in entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory(&e)?;
            if m.metadata.contains_key(MNEMO_META_KIND)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || m.metadata.contains_key(MNEMO_META_INVALID_AT)
                || m.is_expired(now)
                || !visibility.shows(&m)
            {
                continue;
            }
            if m.metadata
                .get("scaffold")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if !is_confirmed_active(&m, now) {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Classify a memory with optional repository ref-drift detection (reusing
    /// [`Mnemo::stale_refs`] when `workdir` is provided).
    pub fn classify_memory_with_repo(
        &mut self,
        m: &Memory,
        workdir: Option<&Path>,
    ) -> Result<EpistemicState> {
        let now = now_secs();
        let mut drifted = Vec::new();
        if let Some(dir) = workdir {
            let stale_map: BTreeMap<Ulid, Vec<String>> =
                self.stale_refs(dir)?
                    .into_iter()
                    .fold(BTreeMap::new(), |mut acc, s| {
                        acc.entry(s.id).or_default().push(s.what);
                        acc
                    });
            if let Some(rs) = stale_map.get(&m.id) {
                drifted.extend(rs.iter().cloned());
            }
        }
        Ok(classify_memory(m, now, &drifted))
    }

    /// v0.26.0 (`spec.v0260` rev 2, `REV-028.1`, `REV-031.3`, `REV-031.4`):
    /// strictly read-only decision-lineage query (`VisibilitySet::DEFAULT`,
    /// never exposes `Visibility::Private` or unverified `SECURITY` findings).
    ///
    /// Resolves:
    /// 1. Exact `--ref` match (bare path, `file:<path>[@sha]`, `git:<sha>`,
    ///    `pr:<n>`, `doc:<name>[@ver]`, `campaign:<slug>`, `url:<url>`,
    ///    `ticket:<id>`, or direct key/ULID);
    /// 2. Optional local file SHA-256 match (when `opts.workdir` is set and
    ///    `opts.target` points to an existing local file <= 4 MiB);
    /// 3. High-confidence hybrid/lexical recall (`>= 0.55`) within the
    ///    requested `--as-of` / `--between` date window.
    ///
    /// Walks keyed `_mnemo.superseded_by` / `_mnemo.invalid_at` chains,
    /// `--link` edges, related tasks, non-private/non-unverified-SECURITY
    /// findings, and matching open project essence questions. Enforces the
    /// strict `[Unknown]` gate (never pads with `< 0.55` semantic neighbors).
    pub fn why(&mut self, opts: &WhyOptions) -> Result<WhyReport> {
        let target = opts.target.trim();
        if target.is_empty() {
            return Err(MnemoError::Invalid("why: target must not be empty".into()));
        }
        if opts.as_of.is_some() && opts.between.is_some() {
            return Err(MnemoError::Invalid(
                "why: pass EITHER --as-of or --between, not both".into(),
            ));
        }

        let now = now_secs();
        let eval_now = opts.as_of.unwrap_or(now);
        let vis = VisibilitySet::DEFAULT;
        let agent_filter: Option<&str> = match opts.agent_id.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(MnemoError::Invalid(
                        "why: agent_id must not be empty or whitespace".into(),
                    ));
                }
                Some(trimmed)
            }
            None => None,
        };

        // Precompute local repo ref-drift map when workdir is provided.
        let drifted_map: BTreeMap<Ulid, Vec<String>> = match opts.workdir.as_deref() {
            Some(dir) => self.stale_refs(dir).unwrap_or_default().into_iter().fold(
                BTreeMap::new(),
                |mut acc, s| {
                    acc.entry(s.id).or_default().push(s.what);
                    acc
                },
            ),
            None => BTreeMap::new(),
        };

        // Optional local file SHA-256 digest when target names an existing file.
        let local_sha256 = opts
            .workdir
            .as_deref()
            .and_then(|dir| compute_local_file_sha256(dir, target));

        // Load all live non-deleted fact records visible under DEFAULT (including
        // superseded versions for lineage walking).
        let fact_entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT))
            .cloned()
            .collect();

        let mut all_facts: BTreeMap<Ulid, Memory> = BTreeMap::new();
        let mut by_key: HashMap<KeySlot, Vec<Ulid>> = HashMap::new();
        for e in &fact_entries {
            let m = self.read_memory(e)?;
            if m.metadata.contains_key(MNEMO_META_KIND) || is_tombstone(&m) || !vis.shows(&m) {
                continue;
            }
            if m.metadata
                .get("scaffold")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(aid) = agent_filter {
                let ess_owner = if m.agent_id != "default" {
                    m.agent_id.as_str()
                } else {
                    m.metadata
                        .get(MNEMO_META_AUTHOR)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(m.agent_id.as_str())
                };
                if ess_owner != aid {
                    continue;
                }
            }
            if let Some(k) = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) {
                let slot = Self::key_slot_for(&m, k);
                by_key.entry(slot).or_default().push(m.id);
            }
            all_facts.insert(m.id, m);
        }

        let target_ulid = Ulid::from_string(target).ok();
        let mut matched: BTreeMap<Ulid, (String, Option<f32>)> = BTreeMap::new();

        // Stage 1: Exact --ref, key, ULID, or local SHA-256 matches.
        for (&id, m) in &all_facts {
            if !in_why_window(m, opts.as_of, opts.between) {
                continue;
            }
            if target_ulid == Some(id) {
                matched.insert(id, ("exact_id".into(), None));
                continue;
            }
            if m.metadata
                .get(MNEMO_META_KEY)
                .and_then(Value::as_str)
                .is_some_and(|k| k == target)
            {
                matched.insert(id, ("exact_key".into(), None));
                continue;
            }
            let refs = extract_string_array(m, MNEMO_META_REFS);
            if refs.iter().any(|r| ref_matches_target(r, target)) {
                matched.insert(id, ("exact_ref".into(), None));
                continue;
            }
            if let Some(ref digest) = local_sha256 {
                let sha_match = m
                    .metadata
                    .get(MNEMO_META_SHA256)
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case(digest))
                    || refs.iter().any(|r| {
                        r.split_once('@').is_some_and(|(_, sha)| {
                            sha.len() >= 7 && digest.starts_with(&sha.to_ascii_lowercase())
                        })
                    });
                if sha_match {
                    matched.insert(id, ("sha256".into(), None));
                }
            }
        }

        // Stage 2: High-confidence hybrid/lexical recall (>= 0.55) when no exact
        // ref/id/key/sha256 matched (or to supplement query targets).
        // RB-026.2: treat bare repo file paths (`src/auth/new_file.rs`, `Cargo.toml`)
        // as explicit ref targets so unanchored files return `[Unknown]` instead of
        // fuzzy sibling BM25 matches.
        let is_explicit_ref_target = target_ulid.is_some()
            || target.starts_with("file:")
            || target.starts_with("git:")
            || target.starts_with("pr:")
            || target.starts_with("doc:")
            || target.starts_with("campaign:")
            || target.starts_with("url:")
            || target.starts_with("ticket:")
            || looks_like_bare_file_path(target);
        if matched.is_empty() && !is_explicit_ref_target && self.is_v9() {
            let (query_vec, used_embedder) = if let Some(emb) = self.embedder() {
                match emb.embed_query(&[target]) {
                    Ok(mut vs) if !vs.is_empty() => (vs.pop().unwrap(), true),
                    _ => (Vec::new(), false),
                }
            } else {
                (Vec::new(), false)
            };
            let mut req = RecallRequest::new(query_vec)
                .keywords(target.to_string())
                .top_k(16)
                .visibility(vis)
                .track_access(false);
            if let Some(aid) = agent_filter {
                req = req.agent(aid);
            }
            if used_embedder {
                req = req.text(target.to_string());
            }
            // RB-026.2: in embedderless fallback, NEVER normalize BM25 with
            // `PerBrainMax` (which maps the sole weak match to `1.0` and defeats
            // `WHY_CONFIDENCE_THRESHOLD`); use `CalibratedFallback` (`<= 0.65`).
            let kw_norm = if used_embedder {
                super::recall::KwNormalization::PerBrainMax
            } else {
                super::recall::KwNormalization::CalibratedFallback
            };
            if let Ok(resp) = self.recall_budgeted_with_kw(&req, kw_norm) {
                let query_tokens = significant_tokens(target);
                for h in resp.hits {
                    if h.score < WHY_CONFIDENCE_THRESHOLD {
                        continue;
                    }
                    if !all_facts.contains_key(&h.memory.id) {
                        continue;
                    }
                    if !in_why_window(&h.memory, opts.as_of, opts.between) {
                        continue;
                    }
                    if !used_embedder && !lexical_overlap_passes(&h.memory, target, &query_tokens) {
                        continue;
                    }
                    matched
                        .entry(h.memory.id)
                        .or_insert_with(|| ("hybrid".into(), Some(h.score)));
                }
            }
        }

        // Stage 3: Walk keyed supersession lineage chains (per KeySlot so distinct
        // Scope::Private agent slots are never conflated — RB-026.2) and `--link`
        // edges (1 hop, strictly VisibilitySet::DEFAULT).
        let seed_ids: Vec<Ulid> = matched.keys().copied().collect();
        let mut matched_slots: HashSet<KeySlot> = HashSet::new();
        let mut matched_keys: BTreeSet<String> = BTreeSet::new();
        for id in &seed_ids {
            if let Some(m) = all_facts.get(id) {
                if let Some(k) = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) {
                    matched_slots.insert(Self::key_slot_for(m, k));
                    matched_keys.insert(k.to_string());
                }
            }
        }
        // Include full keyed chains for every matched KeySlot (subject to window).
        for slot in &matched_slots {
            if let Some(chain_ids) = by_key.get(slot) {
                for &cid in chain_ids {
                    if let Some(cm) = all_facts.get(&cid) {
                        if in_why_window(cm, opts.as_of, opts.between) {
                            matched
                                .entry(cid)
                                .or_insert_with(|| ("lineage".into(), None));
                        }
                    }
                }
            }
        }
        // Walk `_mnemo.links` from seed records (outgoing links) and incoming links
        // pointing at seed ULIDs/keys (respecting KeySlot boundaries).
        let mut link_targets: HashSet<String> = HashSet::new();
        for id in &seed_ids {
            link_targets.insert(id.to_string());
            if let Some(m) = all_facts.get(id) {
                if let Some(k) = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) {
                    link_targets.insert(k.to_string());
                }
                for lnk in extract_string_array(m, MNEMO_META_LINKS) {
                    if let Ok(lid) = Ulid::from_string(&lnk) {
                        if let Some(lm) = all_facts.get(&lid) {
                            if in_why_window(lm, opts.as_of, opts.between) {
                                matched.entry(lid).or_insert_with(|| ("link".into(), None));
                            }
                        }
                    } else {
                        // Resolve key links within the seed's own slot or the shared slot.
                        let same_slot = Self::key_slot_for(m, &lnk);
                        let shared_slot = KeySlot {
                            scope_owner: None,
                            key: lnk.clone(),
                        };
                        for slot in [&same_slot, &shared_slot] {
                            if let Some(chain_ids) = by_key.get(slot) {
                                for &cid in chain_ids {
                                    if let Some(cm) = all_facts.get(&cid) {
                                        if in_why_window(cm, opts.as_of, opts.between) {
                                            matched
                                                .entry(cid)
                                                .or_insert_with(|| ("link".into(), None));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // Incoming links: another visible fact linking to a seed record.
        if !link_targets.is_empty() {
            for (&id, m) in &all_facts {
                if matched.contains_key(&id) || !in_why_window(m, opts.as_of, opts.between) {
                    continue;
                }
                let links = extract_string_array(m, MNEMO_META_LINKS);
                if links.iter().any(|l| link_targets.contains(l)) {
                    matched.insert(id, ("link".into(), None));
                }
            }
        }

        // Partition matched records by deterministic EpistemicState.
        let mut facts = Vec::new();
        let mut unconfirmed = Vec::new();
        let mut hypotheses = Vec::new();
        let mut history = Vec::new();

        // v0.28.0 (`REV-034.1`): index visible keys by `_mnemo.event_id` so
        // `why` surfaces coupled sibling keys changed in the same atomic commit
        // without ever leaking private records (`all_facts` is already filtered
        // by `VisibilitySet::DEFAULT`).
        let mut keys_by_event: HashMap<String, BTreeSet<String>> = HashMap::new();
        for m in all_facts.values() {
            if let (Some(eid), Some(k)) = (
                m.metadata
                    .get(crate::memory::MNEMO_META_EVENT_ID)
                    .and_then(Value::as_str),
                m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str),
            ) {
                keys_by_event
                    .entry(eid.to_string())
                    .or_default()
                    .insert(k.to_string());
            }
        }

        for (id, (reason, score)) in &matched {
            let Some(m) = all_facts.get(id) else {
                continue;
            };
            let drifted = if opts.as_of.is_some() {
                // Historical `--as-of` evaluates state as of that timestamp, not
                // current working-tree drift.
                &[][..]
            } else {
                drifted_map.get(id).map(Vec::as_slice).unwrap_or(&[])
            };
            let state = classify_at(m, eval_now, opts.as_of, drifted);
            let mut entry = build_why_entry(m, state.clone(), reason, *score, false);
            if let Some(ref eid) = entry.event_id {
                if let Some(ks) = keys_by_event.get(eid) {
                    entry.coupled_keys = ks
                        .iter()
                        .filter(|k| entry.key.as_deref() != Some(k.as_str()))
                        .cloned()
                        .collect();
                }
            }
            match state {
                EpistemicState::Fact { .. } => facts.push(entry),
                EpistemicState::Unconfirmed => unconfirmed.push(entry),
                EpistemicState::Hypothesis => hypotheses.push(entry),
                EpistemicState::Stale { .. } | EpistemicState::Superseded { .. } => {
                    history.push(entry)
                }
                EpistemicState::Unknown => {}
            }
        }

        // Deterministic chronological ordering: active newest-first; history oldest-first.
        facts.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        unconfirmed.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        hypotheses.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
        history.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));

        // Collect all ref/id/key anchors for matching tasks & findings.
        let mut anchor_tokens: BTreeSet<String> = BTreeSet::new();
        anchor_tokens.insert(target.to_string());
        for k in &matched_keys {
            anchor_tokens.insert(k.clone());
        }
        for id in matched.keys() {
            anchor_tokens.insert(id.to_string());
        }

        // Gather all findings once so we can both filter related findings and
        // build the held unverified SECURITY finding set for task redaction (RB-026.2).
        let all_findings = self.findings(&FindingFilter::default()).unwrap_or_default();
        let held_security: HashSet<(String, u64, u64)> = all_findings
            .iter()
            .filter(|f| f.category.eq_ignore_ascii_case("SECURITY") && f.status != "verified")
            .filter_map(|f| parse_finding_id_key(&f.id))
            .collect();

        // Related tasks (VisibilitySet::DEFAULT, excluding private tasks and
        // tasks referencing unverified SECURITY findings — RB-026.2).
        let mut related_tasks = Vec::new();
        if let Ok(tasks) = self.tasks(None, None) {
            for t in tasks {
                let Ok(rec) = self.get(&t.id) else {
                    continue;
                };
                if !vis.shows(&rec) {
                    continue;
                }
                if let Some(aid) = agent_filter {
                    if t.owner.as_deref() != Some(aid) && t.creator != aid {
                        continue;
                    }
                }
                if !held_security.is_empty()
                    && t.refs
                        .iter()
                        .filter_map(|r| parse_finding_id_key(r))
                        .any(|k| held_security.contains(&k))
                {
                    continue;
                }
                let task_updated = t
                    .history
                    .last()
                    .and_then(|h| h.get("at"))
                    .and_then(Value::as_i64)
                    .unwrap_or(t.created_at);
                if let Some(cutoff) = opts.as_of {
                    if t.created_at > cutoff {
                        continue;
                    }
                }
                if let Some((start, end)) = opts.between {
                    if t.created_at > end || task_updated < start {
                        continue;
                    }
                }
                let hit = t.slug == target
                    || t.refs
                        .iter()
                        .any(|r| anchor_tokens.contains(r) || ref_matches_target(r, target));
                if hit {
                    related_tasks.push(WhyRelatedTask {
                        slug: t.slug,
                        title: t.title,
                        status: t.status,
                        refs: t.refs,
                        updated_at: task_updated,
                    });
                }
            }
        }
        related_tasks.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.slug.cmp(&b.slug)));

        // Related findings: STRICTLY exclude Visibility::Private AND unverified SECURITY findings!
        let mut related_findings = Vec::new();
        for f in all_findings {
            if f.category.eq_ignore_ascii_case("SECURITY") && f.status != "verified" {
                continue;
            }
            if let Ok(rec) = self.get(&f.record_id) {
                if !vis.shows(&rec) {
                    continue;
                }
            } else {
                continue;
            }
            if let Some(aid) = agent_filter {
                if f.author.as_deref() != Some(aid) {
                    continue;
                }
            }
            if let Some(cutoff) = opts.as_of {
                if f.created_at > cutoff {
                    continue;
                }
            }
            if let Some((start, end)) = opts.between {
                if f.created_at < start || f.created_at > end {
                    continue;
                }
            }
            let hit = f.id.eq_ignore_ascii_case(target)
                || f.refs
                    .iter()
                    .any(|r| anchor_tokens.contains(r) || ref_matches_target(r, target));
            if hit {
                related_findings.push(WhyRelatedFinding {
                    id: f.id,
                    category: f.category,
                    priority: f.priority,
                    status: f.status,
                    title: f.title,
                    refs: f.refs,
                });
            }
        }

        // Matching open project essence questions (`section == "open"`, `status == "open"`).
        let mut open_questions = Vec::new();
        let ess_entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_ESSENCE && (r.flags & ROW_SUPERSEDED == 0))
            })
            .cloned()
            .collect();
        let q_tokens = significant_tokens(target);
        for e in ess_entries {
            let m = self.read_memory(&e)?;
            if !vis.shows(&m)
                || m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str)
                    != Some(MNEMO_META_KIND_ESSENCE)
                || m.metadata.contains_key(MNEMO_META_THREAD)
                || m.metadata.get(MNEMO_META_SECTION).and_then(Value::as_str) != Some("open")
                || m.metadata.get(MNEMO_META_STATUS).and_then(Value::as_str) == Some("resolved")
            {
                continue;
            }
            if let Some(aid) = agent_filter {
                let ess_owner = if m.agent_id != "default" {
                    m.agent_id.as_str()
                } else {
                    m.metadata
                        .get(MNEMO_META_AUTHOR)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(m.agent_id.as_str())
                };
                if ess_owner != aid {
                    continue;
                }
            }
            if !in_why_window(&m, opts.as_of, opts.between) {
                continue;
            }
            let refs = extract_string_array(&m, MNEMO_META_REFS);
            let ref_hit = refs
                .iter()
                .any(|r| anchor_tokens.contains(r) || ref_matches_target(r, target));
            let text_hit = !q_tokens.is_empty() && lexical_overlap_passes(&m, target, &q_tokens);
            if ref_hit || text_hit {
                open_questions.push(WhyOpenQuestion {
                    id: m.id.to_string(),
                    content: m.content,
                    created_at: m.created_at,
                });
            }
        }
        open_questions.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));

        let mut report = WhyReport {
            target: target.to_string(),
            as_of: opts.as_of,
            between: opts.between,
            status: String::new(),
            status_badge: String::new(),
            facts,
            unconfirmed,
            hypotheses,
            history,
            related_tasks,
            related_findings,
            open_questions,
            federated: false,
            degraded: Vec::new(),
            truncated: false,
        };
        report.refresh_status();
        let (_, truncated) = report.render_text(opts.budget_bytes);
        report.truncated = truncated;
        Ok(report)
    }

    /// v0.26.0 (`spec.v0260` rev 2) + v0.34.0 (`REV-044.3`): strictly read-only,
    /// privacy-safe decision brief (`VisibilitySet::DEFAULT`, excludes
    /// `Visibility::Private`, unverified `SECURITY` findings, and raw
    /// prompts/turns; runs `redact::sanitize_for_share` across all emitted text).
    pub fn brief(&mut self, opts: &BriefOptions) -> Result<BriefReport> {
        let now = now_secs();
        let drifted_map: BTreeMap<Ulid, Vec<String>> = match opts.workdir.as_deref() {
            Some(dir) => self.stale_refs(dir).unwrap_or_default().into_iter().fold(
                BTreeMap::new(),
                |mut acc, s| {
                    acc.entry(s.id).or_default().push(s.what);
                    acc
                },
            ),
            None => BTreeMap::new(),
        };

        let fact_entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT))
            .cloned()
            .collect();

        let mut memories = Vec::with_capacity(fact_entries.len());
        for e in &fact_entries {
            memories.push(self.read_memory(e)?);
        }

        build_brief_from_memories(memories, now, &drifted_map, opts)
    }

    /// v0.26.0 (`REV-030.3`, `REV-031.2`): strictly read-only lookup of live
    /// `VisibilitySet::DEFAULT` non-system fact records that carry at least one
    /// local repository path ref (`local_repo_file_ref`). Used by `mnemo hook
    /// pre-tool-use` and Antigravity `PreInvocation` edit guardrails (zero
    /// embedder; never exposes private records or unverified SECURITY findings).
    pub fn guardrail_candidates(
        &mut self,
        workdir: Option<&Path>,
    ) -> Result<Vec<(Memory, EpistemicState, Vec<String>)>> {
        let now = now_secs();
        let vis = VisibilitySet::DEFAULT;
        let drifted_map: BTreeMap<Ulid, Vec<String>> = match workdir {
            Some(dir) => self.stale_refs(dir).unwrap_or_default().into_iter().fold(
                BTreeMap::new(),
                |mut acc, s| {
                    acc.entry(s.id).or_default().push(s.what);
                    acc
                },
            ),
            None => BTreeMap::new(),
        };

        let entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| {
                    r.kind == ROW_KIND_FACT
                        && (r.flags & ROW_SUPERSEDED == 0)
                        && (r.flags & ROW_HAS_TTL == 0 || now < r.expires_at)
                })
            })
            .cloned()
            .collect();

        let mut out = Vec::new();
        for e in entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory(&e)?;
            if m.metadata.contains_key(MNEMO_META_KIND)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || m.metadata.contains_key(MNEMO_META_INVALID_AT)
                || is_tombstone(&m)
                || m.is_expired(now)
                || !vis.shows(&m)
                || visibility_of(&m) == "private"
            {
                continue;
            }
            if m.metadata
                .get("scaffold")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let refs = extract_string_array(&m, MNEMO_META_REFS);
            let mut local_paths = Vec::new();
            for r in &refs {
                if let Some(p) = local_repo_file_ref(r) {
                    let norm = p.replace('\\', "/");
                    let norm = norm
                        .trim_start_matches("./")
                        .trim_end_matches('/')
                        .to_string();
                    if !norm.is_empty() && !local_paths.contains(&norm) {
                        local_paths.push(norm);
                    }
                }
            }
            if local_paths.is_empty() {
                continue;
            }
            let drifted = drifted_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
            let state = classify_memory(&m, now, drifted);
            out.push((m, state, local_paths));
        }
        out.sort_by(|a, b| {
            b.0.created_at
                .cmp(&a.0.created_at)
                .then(a.0.id.cmp(&b.0.id))
        });
        Ok(out)
    }

    /// v0.26.0 (`REV-030.1`, `REV-031.4`): strictly read-only activity check
    /// for capture-on-finish consolidation nudges (`task update ready|done`,
    /// `UserPromptSubmit`/`PreInvocation`, and opt-in `MNEMO_STOP_CONSOLIDATE=1`).
    pub fn consolidation_activity(
        &mut self,
        since_ts: Option<i64>,
        since_id: Option<Ulid>,
        task_slug: Option<&str>,
    ) -> Result<ConsolidationActivity> {
        let now = now_secs();
        let fact_entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT && (r.flags & ROW_SUPERSEDED == 0))
            })
            .cloned()
            .collect();

        let report_key = task_slug.map(|s| format!("report.{s}"));
        let mut last_fact_ts = 0i64;
        let mut last_fact_id: Option<Ulid> = None;
        let mut has_decision_since = false;

        for e in fact_entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory_meta(&e)?;
            if m.metadata.contains_key(MNEMO_META_KIND)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || m.metadata.contains_key(MNEMO_META_INVALID_AT)
                || is_tombstone(&m)
                || m.is_expired(now)
            {
                continue;
            }
            if m.metadata
                .get("scaffold")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let ts = m
                .metadata
                .get(MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(m.created_at)
                .max(m.created_at);
            if ts > last_fact_ts || (ts == last_fact_ts && last_fact_id.is_none_or(|id| m.id > id))
            {
                last_fact_ts = ts;
                last_fact_id = Some(m.id);
            }
            let key = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str);
            let is_task_report = report_key.as_deref().is_some_and(|rk| key == Some(rk));
            if let Some(since) = since_ts {
                let is_after = ts > since || (ts == since && since_id.is_none_or(|sid| m.id > sid));
                if is_after && !is_task_report {
                    has_decision_since = true;
                }
            }
            if let Some(slug) = task_slug {
                if !is_task_report {
                    let refs = extract_string_array(&m, MNEMO_META_REFS);
                    if refs.iter().any(|r| r == slug) || key.is_some_and(|k| k.contains(slug)) {
                        has_decision_since = true;
                    }
                }
            }
        }

        // RB-026.4: pre-filter turn entries using in-memory RowV9 metadata
        // (`kind`, `created_at`, `expires_at`, and `e.id`) BEFORE decrypting,
        // and decode with `read_memory_meta` (skipping fp16 vector pages) so
        // historical turns are never decrypted or dequantized.
        let turn_entries: Vec<_> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| {
                    if r.kind != ROW_KIND_TURN {
                        return false;
                    }
                    if (r.flags & ROW_HAS_TTL != 0) && now >= r.expires_at {
                        return false;
                    }
                    match since_ts {
                        Some(since) => {
                            r.created_at > since
                                || (r.created_at == since
                                    && since_id.is_none_or(|sid| e.id > sid.0))
                        }
                        None => {
                            last_fact_ts == 0
                                || r.created_at > last_fact_ts
                                || (r.created_at == last_fact_ts
                                    && last_fact_id.is_none_or(|fid| e.id > fid.0))
                        }
                    }
                })
            })
            .cloned()
            .collect();

        let mut non_marker_turns_since = 0usize;
        for e in turn_entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            let after_cutoff = match since_ts {
                Some(since) => {
                    m.created_at > since
                        || (m.created_at == since && since_id.is_none_or(|sid| m.id > sid))
                }
                None => {
                    last_fact_ts == 0
                        || m.created_at > last_fact_ts
                        || (m.created_at == last_fact_ts
                            && last_fact_id.is_none_or(|fid| m.id > fid))
                }
            };
            if !after_cutoff {
                continue;
            }
            let marker = m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
                || crate::transcript::is_marker_only(&m.content);
            if !marker {
                non_marker_turns_since += 1;
            }
        }

        Ok(ConsolidationActivity {
            last_fact_ts,
            non_marker_turns_since,
            has_decision_since,
        })
    }
}

/// Validate that `existing` is a live, non-tombstone, non-superseded, non-system
/// fact record eligible for epistemic confirmation or demotion (`RB-026.1`).
pub(super) fn check_epistemic_target(existing: &Memory) -> Result<()> {
    if is_tombstone(existing) {
        return Err(MnemoError::Invalid(format!(
            "cannot set epistemic state on tombstone record {}",
            existing.id
        )));
    }
    if existing.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
        || existing.metadata.contains_key(MNEMO_META_INVALID_AT)
    {
        return Err(MnemoError::Invalid(format!(
            "cannot set epistemic state on superseded record {} (use the live version instead)",
            existing.id
        )));
    }
    if let Some(kind) = existing
        .metadata
        .get(MNEMO_META_KIND)
        .and_then(Value::as_str)
    {
        return Err(MnemoError::Invalid(format!(
            "cannot set epistemic state on non-fact system record {} (kind='{kind}')",
            existing.id
        )));
    }
    Ok(())
}

fn extract_string_array(m: &Memory, key: &str) -> Vec<String> {
    m.metadata
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether `target` looks like a bare repo file path (`src/auth/new_file.rs`,
/// `Cargo.toml`) so `Mnemo::why` treats it as an explicit ref target (`RB-026.2`).
fn looks_like_bare_file_path(target: &str) -> bool {
    let t = target.trim();
    if t.is_empty() || t.contains(char::is_whitespace) || t.contains("://") {
        return false;
    }
    if t.contains('/') || t.contains('\\') {
        return true;
    }
    const EXTS: &[&str] = &[
        ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".md", ".toml", ".json", ".yaml",
        ".yml", ".sql", ".sh", ".swift", ".kt", ".kts", ".java", ".c", ".h", ".cpp", ".hpp",
        ".html", ".css", ".scss", ".txt", ".cfg", ".ini", ".lock", ".xml", ".gradle",
    ];
    EXTS.iter()
        .any(|ext| t.len() > ext.len() && t.to_ascii_lowercase().ends_with(ext))
}

/// Canonical `(PREFIX, batch, item)` key for finding IDs like `RB-026.1`
/// (matching `export.rs` so `RB-026.1` and `RB-0026.1` match identically).
fn parse_finding_id_key(id: &str) -> Option<(String, u64, u64)> {
    let (prefix, rest) = id.trim().split_once('-')?;
    let (a, b) = rest.split_once('.')?;
    if prefix.is_empty()
        || !prefix.bytes().all(|c| c.is_ascii_alphabetic())
        || a.is_empty()
        || b.is_empty()
        || !a.bytes().all(|c| c.is_ascii_digit())
        || !b.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some((
        prefix.to_ascii_uppercase(),
        a.parse().ok()?,
        b.parse().ok()?,
    ))
}

fn in_why_window(m: &Memory, as_of: Option<i64>, between: Option<(i64, i64)>) -> bool {
    if let Some(cutoff) = as_of {
        return m.created_at <= cutoff;
    }
    if let Some((start, end)) = between {
        // RB-026.2: validity overlap — include facts active across [start, end]
        // (created <= end and not invalidated before start), as well as records
        // confirmed or updated inside [start, end].
        let invalid_at = m
            .metadata
            .get(MNEMO_META_INVALID_AT)
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        if m.created_at <= end && invalid_at >= start {
            return true;
        }
        if m.metadata
            .get(MNEMO_META_CONFIRMED_AT)
            .and_then(Value::as_i64)
            .is_some_and(|c| c >= start && c <= end)
        {
            return true;
        }
        if m.metadata
            .get(MNEMO_META_UPDATED_AT)
            .and_then(Value::as_i64)
            .is_some_and(|u| u >= start && u <= end)
        {
            return true;
        }
        return false;
    }
    true
}

fn classify_at(
    m: &Memory,
    eval_now: i64,
    as_of: Option<i64>,
    drifted: &[String],
) -> EpistemicState {
    if let Some(cutoff) = as_of {
        let mut view = m.clone();
        // If superseded *after* `cutoff`, it was still live at `cutoff`.
        if view
            .metadata
            .get(MNEMO_META_INVALID_AT)
            .and_then(Value::as_i64)
            .is_some_and(|inv| inv > cutoff)
        {
            view.metadata.remove(MNEMO_META_INVALID_AT);
            view.metadata.remove(MNEMO_META_SUPERSEDED_BY);
        }
        // If confirmed *after* `cutoff`, it was not confirmed yet at `cutoff`.
        if view
            .metadata
            .get(MNEMO_META_CONFIRMED_AT)
            .and_then(Value::as_i64)
            .is_some_and(|ca| ca > cutoff)
        {
            view.metadata.remove(MNEMO_META_CONFIRMED_AT);
            view.metadata.remove(MNEMO_META_CONFIRMED_BY);
            view.metadata.remove(MNEMO_META_CONFIRMED_VIA);
        }
        return classify_memory(&view, eval_now, drifted);
    }
    classify_memory(m, eval_now, drifted)
}

fn build_why_entry(
    m: &Memory,
    mut state: EpistemicState,
    match_reason: &str,
    score: Option<f32>,
    sanitize: bool,
) -> WhyEntry {
    if sanitize {
        if let EpistemicState::Fact {
            ref mut sources,
            ref mut confirmed_by,
            ..
        } = state
        {
            for s in sources.iter_mut() {
                *s = redact::sanitize_for_share(s);
            }
            if let Some(actor) = confirmed_by.as_mut() {
                *actor = redact::sanitize_for_share(actor);
            }
        }
    }
    let badge = state.badge();
    let content = if sanitize {
        redact::sanitize_for_share(&m.content)
    } else {
        m.content.clone()
    };
    let key = m
        .metadata
        .get(MNEMO_META_KEY)
        .and_then(Value::as_str)
        .map(|k| {
            if sanitize {
                redact::sanitize_for_share(k)
            } else {
                k.to_string()
            }
        });
    let refs = extract_string_array(m, MNEMO_META_REFS)
        .into_iter()
        .map(|r| {
            if sanitize {
                redact::sanitize_for_share(&r)
            } else {
                r
            }
        })
        .collect();
    let links = extract_string_array(m, MNEMO_META_LINKS)
        .into_iter()
        .map(|l| {
            if sanitize {
                redact::sanitize_for_share(&l)
            } else {
                l
            }
        })
        .collect();
    let event_id = m
        .metadata
        .get(crate::memory::MNEMO_META_EVENT_ID)
        .and_then(Value::as_str)
        .map(|s| {
            if sanitize {
                redact::sanitize_for_share(s)
            } else {
                s.to_string()
            }
        });
    let commit_message = m
        .metadata
        .get(crate::memory::MNEMO_META_COMMIT_MESSAGE)
        .and_then(Value::as_str)
        .map(|s| {
            if sanitize {
                redact::sanitize_for_share(s)
            } else {
                s.to_string()
            }
        });
    WhyEntry {
        id: m.id.to_string(),
        key,
        content,
        epistemic: state,
        badge,
        created_at: m.created_at,
        updated_at: m
            .metadata
            .get(MNEMO_META_UPDATED_AT)
            .and_then(Value::as_i64),
        invalid_at: m
            .metadata
            .get(MNEMO_META_INVALID_AT)
            .and_then(Value::as_i64),
        refs,
        links,
        match_reason: match_reason.to_string(),
        score,
        brain: None,
        brain_mode: None,
        event_id,
        commit_message,
        coupled_keys: Vec::new(),
    }
}

fn compute_local_file_sha256(workdir: &Path, target: &str) -> Option<String> {
    let norm = normalize_ref(target);
    let bare = norm.strip_prefix("file:").unwrap_or(&norm);
    if bare.contains(':') || bare.starts_with('/') || bare.contains("..") {
        return None;
    }
    let full = workdir.join(bare);
    let meta = std::fs::metadata(&full).ok()?;
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(&full).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn significant_tokens(s: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "that", "this", "from", "into", "about", "what", "why",
        "when", "where", "how", "did", "was", "were", "are", "have", "has", "not", "use", "using",
    ];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        let tok = raw.to_ascii_lowercase();
        if tok.len() >= 3 && !STOP.contains(&tok.as_str()) && seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

fn lexical_overlap_passes(m: &Memory, target: &str, query_tokens: &[String]) -> bool {
    let mut hay = m.content.to_ascii_lowercase();
    if let Some(k) = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) {
        hay.push(' ');
        hay.push_str(&k.to_ascii_lowercase());
    }
    for r in extract_string_array(m, MNEMO_META_REFS) {
        hay.push(' ');
        hay.push_str(&r.to_ascii_lowercase());
    }
    let target_lc = target.trim().to_ascii_lowercase();
    if target_lc.len() >= 3 && hay.contains(&target_lc) {
        return true;
    }
    if query_tokens.is_empty() {
        return false;
    }
    let hits = query_tokens
        .iter()
        .filter(|t| hay.contains(t.as_str()))
        .count();
    hits * 2 >= query_tokens.len()
}

fn resolve_git_since(workdir: &Path, git_ref: &str) -> Result<(i64, Vec<String>)> {
    if git_ref.starts_with('-') {
        return Err(MnemoError::Invalid(format!(
            "brief --since: invalid git revision '{git_ref}'"
        )));
    }
    let ts_out = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args([
            "show",
            "-s",
            "--format=%ct",
            &format!("{git_ref}^{{commit}}"),
        ])
        .output()
        .map_err(|e| MnemoError::Invalid(format!("brief --since: failed to run git: {e}")))?;
    if !ts_out.status.success() {
        let err = String::from_utf8_lossy(&ts_out.stderr).trim().to_string();
        return Err(MnemoError::Invalid(format!(
            "brief --since '{git_ref}': not a YYYY-MM-DD date or valid git revision ({err})"
        )));
    }
    let ts: i64 = String::from_utf8_lossy(&ts_out.stdout)
        .trim()
        .parse()
        .map_err(|_| {
            MnemoError::Invalid(format!(
                "brief --since '{git_ref}': could not parse commit timestamp"
            ))
        })?;

    let diff_out = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args([
            "diff",
            "--name-only",
            "--no-renames",
            &format!("{git_ref}..HEAD"),
            "--",
        ])
        .output()
        .ok();
    let files = match diff_out {
        Some(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.replace('\\', "/"))
            .collect(),
        _ => Vec::new(),
    };
    Ok((ts, files))
}

/// Maximum number of individual `[Unknown]` changed-file lines emitted before
/// summarizing the remainder as `+N more changed files without confirmed decisions`.
const MAX_UNKNOWN_FILE_LINES: usize = 15;

fn resolve_git_diff_files(workdir: &Path, range: &str) -> Result<Vec<String>> {
    let trimmed = range.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(MnemoError::Invalid(format!(
            "brief --diff: invalid git diff range '{range}'"
        )));
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(workdir)
        .args(["diff", "--name-only", "--no-renames", trimmed, "--"])
        .output()
        .map_err(|e| MnemoError::Invalid(format!("brief --diff: failed to run git: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(MnemoError::Invalid(format!(
            "brief --diff '{trimmed}': git diff failed ({err})"
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/").trim_start_matches("./").to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

fn is_dead_end_or_lesson(m: &Memory) -> bool {
    if m.metadata
        .get(MNEMO_META_KEY)
        .and_then(Value::as_str)
        .is_some_and(|k| k.starts_with("dead_end.") || k.starts_with("lesson."))
    {
        return true;
    }
    m.metadata
        .get("_mnemo.wiki_section")
        .and_then(Value::as_str)
        == Some("dead-ends")
}

fn is_unverified_security_record(m: &Memory) -> bool {
    m.metadata
        .get(MNEMO_META_CATEGORY)
        .and_then(Value::as_str)
        .is_some_and(|c| c.eq_ignore_ascii_case("SECURITY"))
        && m.metadata.get(MNEMO_META_STATUS).and_then(Value::as_str)
            != Some(finding_status::VERIFIED)
}

fn normalize_changed_file(raw: &str) -> String {
    let norm = raw.trim().replace('\\', "/");
    let stripped = norm.strip_prefix("file:").unwrap_or(&norm);
    stripped.trim_start_matches("./").to_string()
}

/// Shared brief builder used by both [`Mnemo::brief`] (encrypted `.mnemo` brain)
/// and [`brief_from_export`] (committed `docs/brain.md` or `mnemo render --wiki`
/// directory) to guarantee identical privacy, redaction, file/diff scoping,
/// `dead_ends` partitioning, `[Unknown]` gap capping, and Markdown rendering.
fn build_brief_from_memories(
    memories: Vec<Memory>,
    now: i64,
    drifted_map: &BTreeMap<Ulid, Vec<String>>,
    opts: &BriefOptions,
) -> Result<BriefReport> {
    let vis = VisibilitySet::DEFAULT;

    // Resolve `--since`: YYYY-MM-DD calendar date OR git revision.
    let mut since_ts: Option<i64> = None;
    let mut since_touched_files: Vec<String> = Vec::new();
    if let Some(raw_since) = opts
        .since
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Ok(ts) = parse_date_ymd(raw_since) {
            since_ts = Some(ts);
        } else if let Some(dir) = opts.workdir.as_deref() {
            let (ts, files) = resolve_git_since(dir, raw_since)?;
            since_ts = Some(ts);
            since_touched_files = files;
        } else {
            return Err(MnemoError::Invalid(format!(
                "brief --since '{raw_since}': expected YYYY-MM-DD or a git ref inside a git repository"
            )));
        }
    }

    // Resolve explicit `--files` and `--diff <RANGE>` changed file list.
    let has_diff = opts
        .diff
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let scoped_by_files = !opts.files.is_empty() || has_diff;
    let mut changed_files: Vec<String> = Vec::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    for raw in &opts.files {
        let f = normalize_changed_file(raw);
        if !f.is_empty() && seen_files.insert(f.clone()) {
            changed_files.push(f);
        }
    }
    if let Some(range) = opts
        .diff
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let dir_owned;
        let dir = match opts.workdir.as_deref() {
            Some(d) => d,
            None => {
                dir_owned = std::env::current_dir().map_err(|e| {
                    MnemoError::Invalid(format!(
                        "brief --diff '{range}': could not determine working directory: {e}"
                    ))
                })?;
                &dir_owned
            }
        };
        for raw in resolve_git_diff_files(dir, range)? {
            let f = normalize_changed_file(&raw);
            if !f.is_empty() && seen_files.insert(f.clone()) {
                changed_files.push(f);
            }
        }
    }

    let ref_prefix = opts
        .ref_prefix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut facts = Vec::new();
    let mut dead_ends = Vec::new();
    let mut unconfirmed = Vec::new();
    let mut hypotheses = Vec::new();
    let mut superseded_or_stale = Vec::new();

    for m in &memories {
        // Strictly exclude system kinds (turns/raw prompts, tasks, findings,
        // messages, claims, essence, presence), tombstones, scaffolds,
        // unverified SECURITY records, and private records.
        if m.metadata.contains_key(MNEMO_META_KIND)
            || is_tombstone(m)
            || !vis.shows(m)
            || visibility_of(m) == "private"
            || is_unverified_security_record(m)
        {
            continue;
        }
        if m.metadata
            .get("scaffold")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }

        let refs = extract_string_array(m, MNEMO_META_REFS);

        if scoped_by_files {
            let matches_any_file = !changed_files.is_empty()
                && changed_files
                    .iter()
                    .any(|cf| refs.iter().any(|r| ref_matches_file(r, cf)));
            if !matches_any_file {
                continue;
            }
        }

        let record_ts = m
            .metadata
            .get(MNEMO_META_UPDATED_AT)
            .and_then(Value::as_i64)
            .unwrap_or(m.created_at)
            .max(m.created_at);
        if let Some(since) = since_ts {
            let confirmed_ts = m
                .metadata
                .get(MNEMO_META_CONFIRMED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let touches_git_diff = !since_touched_files.is_empty()
                && since_touched_files
                    .iter()
                    .any(|tf| refs.iter().any(|r| ref_matches_file(r, tf)));
            if record_ts < since && confirmed_ts < since && !touches_git_diff {
                continue;
            }
        }

        if let Some(ref pfx) = ref_prefix {
            if !refs.iter().any(|r| ref_matches_prefix(r, pfx)) {
                continue;
            }
        }

        let drifted = drifted_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
        let state = classify_memory(m, now, drifted);
        let entry = build_why_entry(m, state.clone(), "brief", None, true);
        match state {
            EpistemicState::Stale { .. } | EpistemicState::Superseded { .. } => {
                superseded_or_stale.push(entry);
            }
            EpistemicState::Fact { .. }
            | EpistemicState::Unconfirmed
            | EpistemicState::Hypothesis
                if is_dead_end_or_lesson(m) =>
            {
                dead_ends.push(entry);
            }
            EpistemicState::Fact { .. } => facts.push(entry),
            EpistemicState::Unconfirmed => unconfirmed.push(entry),
            EpistemicState::Hypothesis => hypotheses.push(entry),
            EpistemicState::Unknown => {}
        }
    }

    facts.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    dead_ends.sort_by(|a, b| {
        b.epistemic
            .is_confirmed_fact()
            .cmp(&a.epistemic.is_confirmed_fact())
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    unconfirmed.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    hypotheses.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));
    superseded_or_stale.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(a.id.cmp(&b.id)));

    // Compute explicit `[Unknown]` gaps for changed files lacking a confirmed `[Fact]`.
    let gap_files: &[String] = if scoped_by_files {
        &changed_files
    } else {
        &since_touched_files
    };
    let mut uncovered: Vec<String> = Vec::new();
    for tf in gap_files {
        if let Some(ref pfx) = ref_prefix {
            if !ref_matches_prefix(tf, pfx) {
                continue;
            }
        }
        let covered = facts
            .iter()
            .any(|f| f.refs.iter().any(|r| ref_matches_file(r, tf)));
        if !covered {
            uncovered.push(tf.clone());
        }
    }
    let mut unknowns = Vec::new();
    for tf in uncovered.iter().take(MAX_UNKNOWN_FILE_LINES) {
        unknowns.push(redact::sanitize_for_share(&format!(
            "[Unknown] No confirmed [Fact] recorded for changed file {tf}"
        )));
    }
    if uncovered.len() > MAX_UNKNOWN_FILE_LINES {
        let extra = uncovered.len() - MAX_UNKNOWN_FILE_LINES;
        unknowns.push(format!(
            "[Unknown] +{extra} more changed files without confirmed decisions"
        ));
    }
    if facts.is_empty() && unknowns.is_empty() {
        unknowns.push("[Unknown] No confirmed [Fact] records matched this brief scope".into());
    }

    // Optional PR commit trailer pointers (`Mnemo-Ref: <key|id>`).
    let mut pr_trailers = Vec::new();
    if opts.pr {
        let mut seen = BTreeSet::new();
        for f in facts
            .iter()
            .chain(dead_ends.iter().filter(|d| d.epistemic.is_confirmed_fact()))
        {
            let target = f.key.as_deref().unwrap_or(&f.id);
            let line = format!("Mnemo-Ref: {}", redact::sanitize_for_share(target));
            if seen.insert(line.clone()) {
                pr_trailers.push(line);
            }
        }
    }

    let mut report = BriefReport {
        since_label: opts
            .since
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact::sanitize_for_share),
        since_ts,
        ref_prefix: ref_prefix.as_deref().map(redact::sanitize_for_share),
        facts,
        dead_ends,
        unconfirmed,
        hypotheses,
        superseded_or_stale,
        unknowns,
        pr_trailers,
        truncated: false,
    };
    let (_, truncated) = report.render_markdown(opts.budget_bytes);
    report.truncated = truncated;
    Ok(report)
}

/// Upper size bound for any single Markdown export or wiki file read by
/// [`brief_from_export`] (64 MiB). Protects CI/CLI callers against unbounded
/// memory allocation on pathological or hostile inputs.
const MAX_EXPORT_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Read a regular, non-symlink UTF-8 export file with a strict 64 MiB upper bound.
fn read_export_file_bounded(path: &Path, label: &str) -> Result<String> {
    use std::io::Read;

    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MnemoError::NotFound(path.display().to_string())
        } else {
            MnemoError::Invalid(format!("brief --from-export '{label}': {e}"))
        }
    })?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{label}': refusing to follow symlink '{}'",
            path.display()
        )));
    }
    if !ft.is_file() {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{label}': '{}' is not a regular file",
            path.display()
        )));
    }
    if meta.len() > MAX_EXPORT_FILE_BYTES {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{label}': file exceeds 64 MiB limit ({} bytes)",
            meta.len()
        )));
    }
    let file = std::fs::File::open(path).map_err(|e| {
        MnemoError::Invalid(format!(
            "brief --from-export '{label}': failed to open '{}': {e}",
            path.display()
        ))
    })?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
    file.take(MAX_EXPORT_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            MnemoError::Invalid(format!(
                "brief --from-export '{label}': failed to read '{}': {e}",
                path.display()
            ))
        })?;
    if (buf.len() as u64) > MAX_EXPORT_FILE_BYTES {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{label}': file exceeds 64 MiB limit"
        )));
    }
    String::from_utf8(buf).map_err(|e| {
        MnemoError::Invalid(format!(
            "brief --from-export '{label}': failed to read UTF-8 export: {e}"
        ))
    })
}

/// Strictly read-only, zero-passphrase, zero-embedder decision brief directly
/// over a committed `mnemo export --git` Markdown file (e.g. `docs/brain.md`)
/// or a `mnemo render --wiki` directory (e.g. `docs/memory/`).
///
/// Enforces identical `VisibilitySet::DEFAULT` / non-private / non-system /
/// non-scaffold / unverified-`SECURITY` exclusion and
/// [`redact::sanitize_for_share`] redaction as [`Mnemo::brief`]. Refuses
/// symlinks and files exceeding 64 MiB.
pub fn brief_from_export(source: &Path, opts: &BriefOptions) -> Result<BriefReport> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            MnemoError::NotFound(source.display().to_string())
        } else {
            MnemoError::Invalid(format!("brief --from-export '{}': {e}", source.display()))
        }
    })?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{}': refusing to follow symlink",
            source.display()
        )));
    }
    let memories = if ft.is_file() {
        let label = source.display().to_string();
        let text = read_export_file_bounded(source, &label)?;
        parse_git_export_markdown(&text)
    } else if ft.is_dir() {
        parse_wiki_dir(source)?
    } else {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{}': expected a regular Markdown export file or wiki directory",
            source.display()
        )));
    };
    build_brief_from_memories(memories, now_secs(), &BTreeMap::new(), opts)
}

/// Inverse of `export.rs`'s inline code formatter: strips matching backtick
/// delimiters and optional single padding space around inner backticks.
fn uncode_markdown(raw: &str) -> &str {
    let s = raw.trim();
    let ticks = s.bytes().take_while(|&b| b == b'`').count();
    if ticks == 0 || s.len() < ticks * 2 {
        return s;
    }
    let delim = &s[..ticks];
    if !s.ends_with(delim) {
        return s;
    }
    let inner = &s[ticks..s.len() - ticks];
    if inner.len() >= 2 && inner.starts_with(' ') && inner.ends_with(' ') {
        &inner[1..inner.len() - 1]
    } else {
        inner
    }
}

/// Parse an RFC 3339 UTC timestamp (`2026-11-17T18:20:39Z`) or integer unix seconds.
fn parse_rfc3339_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if let Ok(ts) = s.parse::<i64>() {
        return Some(ts);
    }
    let (date_part, time_part) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let day_secs = parse_date_ymd(date_part).ok()?;
    let time_no_z = time_part.trim_end_matches(['Z', 'z']);
    let time_core = time_no_z.split('.').next().unwrap_or(time_no_z);
    let mut parts = time_core.split(':');
    let h: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let sec: i64 = parts.next()?.parse().ok()?;
    if !(0..24).contains(&h) || !(0..60).contains(&m) || !(0..=60).contains(&sec) {
        return None;
    }
    Some(day_secs + h * 3600 + m * 60 + sec)
}

fn parse_memory_type_str(s: &str) -> MemoryType {
    match s.trim().to_ascii_lowercase().as_str() {
        "episodic" => MemoryType::Episodic,
        "procedural" => MemoryType::Procedural,
        "working" => MemoryType::Working,
        _ => MemoryType::Semantic,
    }
}

/// Parse records emitted by `mnemo export --git` (or plain `mnemo export`) Markdown.
fn parse_git_export_markdown(text: &str) -> Vec<Memory> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("## ") else {
            i += 1;
            continue;
        };
        let Ok(id) = Ulid::from_string(rest.trim()) else {
            i += 1;
            continue;
        };
        i += 1;

        let mut memory_type = MemoryType::Semantic;
        let mut agent_id = "default".to_string();
        let mut key_field: Option<String> = None;
        let mut session_id: Option<String> = None;
        let mut scope = Scope::Private;
        let mut created_at = 0i64;
        let mut importance = 0.5f32;
        let mut ttl_secs: Option<i64> = None;
        let mut metadata: serde_json::Map<String, Value> = serde_json::Map::new();
        let mut content = String::new();

        // Parse bullet header lines until a fenced code block or the next `## <ULID>` section.
        while i < lines.len() {
            let cur = lines[i].trim_end_matches('\r');
            if cur.starts_with("## ") {
                break;
            }
            if let Some(val) = cur.strip_prefix("- type:") {
                memory_type = parse_memory_type_str(val);
            } else if let Some(val) = cur.strip_prefix("- agent:") {
                agent_id = uncode_markdown(val).to_string();
            } else if let Some(val) = cur.strip_prefix("- key:") {
                key_field = Some(uncode_markdown(val).to_string());
            } else if let Some(val) = cur.strip_prefix("- session:") {
                session_id = Some(uncode_markdown(val).to_string());
            } else if let Some(val) = cur.strip_prefix("- scope:") {
                scope = if val.trim().eq_ignore_ascii_case("shared") {
                    Scope::Shared
                } else {
                    Scope::Private
                };
            } else if let Some(val) = cur.strip_prefix("- created:") {
                if let Some(ts) = parse_rfc3339_secs(val) {
                    created_at = ts;
                }
            } else if let Some(val) = cur.strip_prefix("- importance:") {
                if let Ok(imp) = val.trim().parse::<f32>() {
                    importance = imp;
                }
            } else if let Some(val) = cur.strip_prefix("- ttl:") {
                let num = val.trim().trim_end_matches('s').trim();
                if let Ok(t) = num.parse::<i64>() {
                    ttl_secs = Some(t);
                }
            } else if let Some(val) = cur.strip_prefix("- metadata:") {
                let raw_json = uncode_markdown(val);
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) {
                    metadata = map;
                }
            } else {
                let tick_run = cur.bytes().take_while(|&b| b == b'`').count();
                if tick_run >= 3 {
                    let after_ticks = cur[tick_run..].trim();
                    if after_ticks.is_empty() || after_ticks == "text" {
                        let close_fence = "`".repeat(tick_run);
                        i += 1;
                        let mut body_lines = Vec::new();
                        while i < lines.len() {
                            let bl = lines[i].trim_end_matches('\r');
                            if bl == close_fence {
                                i += 1;
                                break;
                            }
                            body_lines.push(bl);
                            i += 1;
                        }
                        content = body_lines.join("\n");
                        break;
                    }
                }
            }
            i += 1;
        }

        if let Some(k) = key_field {
            metadata
                .entry(MNEMO_META_KEY.to_string())
                .or_insert_with(|| Value::String(k));
        }

        let mut mem = Memory::new(content, memory_type, Vec::new())
            .with_agent(agent_id)
            .with_scope(scope)
            .with_importance(importance);
        mem.id = id;
        mem.created_at = created_at;
        mem.session_id = session_id;
        mem.ttl_secs = ttl_secs;
        mem.metadata = metadata;
        out.push(mem);
    }

    out
}

/// Strip optional leading YAML frontmatter (`---\n...\n---\n`) from a wiki file.
fn strip_yaml_frontmatter(text: &str) -> &str {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = normalized
        .strip_prefix("---\n")
        .or_else(|| normalized.strip_prefix("---\r\n"))
    else {
        return normalized;
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return &rest[offset..];
        }
    }
    normalized
}

fn synthetic_wiki_ulid(key: &str, ts_secs: i64) -> Ulid {
    if let Ok(u) = Ulid::from_string(key.trim()) {
        return u;
    }
    let digest = Sha256::digest(format!("wiki:{key}").as_bytes());
    let mut buf = [0u8; 16];
    buf[6..16].copy_from_slice(&digest[..10]);
    let rand_80 = u128::from_be_bytes(buf);
    let ts_ms = (ts_secs.max(0) as u64).saturating_mul(1000);
    Ulid::from_parts(ts_ms, rand_80)
}

fn extract_backtick_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(a) = rest.find('`') {
        let after = &rest[a + 1..];
        let Some(b) = after.find('`') else { break };
        let tok = after[..b].trim();
        if !tok.is_empty() {
            out.push(tok.to_string());
        }
        rest = &after[b + 1..];
    }
    out
}

fn apply_wiki_badge(meta: &mut serde_json::Map<String, Value>, badge: &str, date_ts: i64) {
    let b = badge.trim();
    if b.starts_with("[Fact") {
        meta.insert(MNEMO_META_EPISTEMIC.into(), Value::String("fact".into()));
        meta.insert(
            MNEMO_META_CONFIRMED_AT.into(),
            Value::Number(date_ts.into()),
        );
        if let Some(rest) = b.strip_prefix("[Fact · confirmed by ") {
            if let Some(actor) = rest.strip_suffix(']') {
                let actor = actor.trim();
                if !actor.is_empty() {
                    meta.insert(
                        MNEMO_META_CONFIRMED_BY.into(),
                        Value::String(actor.to_string()),
                    );
                }
            }
        }
    } else if b.eq_ignore_ascii_case("[Hypothesis]") {
        meta.insert(
            MNEMO_META_EPISTEMIC.into(),
            Value::String("hypothesis".into()),
        );
    } else if b.starts_with("[Superseded") {
        meta.insert(MNEMO_META_INVALID_AT.into(), Value::Number(date_ts.into()));
    }
}

fn is_wiki_meta_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut has_badge = false;
    let mut has_date = false;
    for part in trimmed.split(" · ") {
        let p = part.trim();
        if !has_badge && p.starts_with("**[") && p.ends_with("]**") && p.len() > 6 {
            has_badge = true;
        } else if !has_date
            && p.starts_with('`')
            && p.ends_with('`')
            && parse_date_ymd(uncode_markdown(p)).is_ok()
        {
            has_date = true;
        }
    }
    has_badge && has_date
}

fn is_wiki_entry_start(lines: &[&str], idx: usize) -> bool {
    let Some(raw_heading) = lines[idx].trim_end_matches('\r').strip_prefix("## ") else {
        return false;
    };
    if uncode_markdown(raw_heading).trim().is_empty() {
        return false;
    }
    let mut j = idx + 1;
    while j < lines.len() && lines[j].trim().is_empty() {
        j += 1;
    }
    j < lines.len() && is_wiki_meta_line(lines[j].trim_end_matches('\r'))
}

fn update_markdown_fence(active: &mut Option<(u8, usize)>, line: &str) {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return;
    }
    let rest = &line[leading_spaces..];
    let first = match rest.as_bytes().first().copied() {
        Some(b'`') | Some(b'~') => rest.as_bytes()[0],
        _ => return,
    };
    let count = rest.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return;
    }
    let after = &rest[count..];
    match *active {
        None => {
            if first == b'`' && after.contains('`') {
                return;
            }
            *active = Some((first, count));
        }
        Some((open_ch, open_len)) => {
            if first == open_ch && count >= open_len && after.trim().is_empty() {
                *active = None;
            }
        }
    }
}

fn parse_wiki_section_file(
    text: &str,
    section_name: &str,
    seen_keys: &mut HashSet<String>,
    out: &mut Vec<Memory>,
) {
    let body = strip_yaml_frontmatter(text);
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;
    let mut outer_fence: Option<(u8, usize)> = None;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if outer_fence.is_some() || !is_wiki_entry_start(&lines, i) {
            update_markdown_fence(&mut outer_fence, line);
            i += 1;
            continue;
        }
        let raw_heading = line.strip_prefix("## ").unwrap_or_default();
        let key = uncode_markdown(raw_heading).trim().to_string();
        i += 1;

        // Skip blank lines before validated metadata line.
        while i < lines.len() && lines[i].trim().is_empty() {
            i += 1;
        }
        let meta_line = lines[i].trim_end_matches('\r').trim();
        i += 1;

        let mut badge = String::new();
        let mut date_ts = 0i64;
        let mut refs: Vec<String> = Vec::new();
        let mut links: Vec<String> = Vec::new();

        for part in meta_line.split(" · ") {
            let p = part.trim();
            if p.starts_with("**") && p.ends_with("**") && p.len() > 4 {
                badge = p[2..p.len() - 2].trim().to_string();
            } else if let Some(rest) = p.strip_prefix("refs:") {
                refs.extend(extract_backtick_tokens(rest));
            } else if let Some(rest) = p.strip_prefix("links:") {
                links.extend(extract_backtick_tokens(rest));
            } else if date_ts == 0 {
                let candidate = uncode_markdown(p);
                if let Ok(ts) = parse_date_ymd(candidate) {
                    date_ts = ts;
                }
            }
        }

        // Collect content lines until the next real wiki entry outside fences.
        let mut content_lines: Vec<&str> = Vec::new();
        let mut entry_fence: Option<(u8, usize)> = None;
        while i < lines.len() {
            let cur = lines[i].trim_end_matches('\r');
            if entry_fence.is_none() && is_wiki_entry_start(&lines, i) {
                break;
            }
            update_markdown_fence(&mut entry_fence, cur);
            content_lines.push(cur);
            i += 1;
        }
        while content_lines.first().is_some_and(|l| l.trim().is_empty()) {
            content_lines.remove(0);
        }
        while content_lines.last().is_some_and(|l| l.trim().is_empty()) {
            content_lines.pop();
        }
        if section_name == "hypotheses"
            && content_lines.last().is_some_and(|l| {
                l.trim_start()
                    .starts_with("Confirm keeper: `mnemo confirm ")
            })
        {
            content_lines.pop();
            while content_lines.last().is_some_and(|l| l.trim().is_empty()) {
                content_lines.pop();
            }
        }
        let content = content_lines.join("\n");

        if !seen_keys.insert(key.clone()) {
            continue;
        }

        let mut metadata = serde_json::Map::new();
        metadata.insert(MNEMO_META_KEY.into(), Value::String(key.clone()));
        if !refs.is_empty() {
            metadata.insert(
                MNEMO_META_REFS.into(),
                Value::Array(refs.into_iter().map(Value::String).collect()),
            );
        }
        if !links.is_empty() {
            metadata.insert(
                MNEMO_META_LINKS.into(),
                Value::Array(links.into_iter().map(Value::String).collect()),
            );
        }
        if section_name == "dead-ends" {
            metadata.insert(
                "_mnemo.wiki_section".into(),
                Value::String("dead-ends".into()),
            );
        }
        if badge.is_empty() {
            match section_name {
                "decisions" => badge = "[Fact]".to_string(),
                "hypotheses" => badge = "[Hypothesis]".to_string(),
                _ => {}
            }
        }
        apply_wiki_badge(&mut metadata, &badge, date_ts);

        let mut mem = Memory::new(content, MemoryType::Semantic, Vec::new());
        mem.id = synthetic_wiki_ulid(&key, date_ts);
        mem.created_at = date_ts;
        mem.metadata = metadata;
        out.push(mem);
    }
}

fn parse_wiki_invariants_file(text: &str, seen_keys: &mut HashSet<String>, out: &mut Vec<Memory>) {
    let body = strip_yaml_frontmatter(text);
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("- **") else {
            i += 1;
            continue;
        };
        let Some((badge, after_badge)) = rest.split_once("** ") else {
            i += 1;
            continue;
        };
        let after_badge = after_badge.trim_start();
        let Some(after_open) = after_badge.strip_prefix('`') else {
            i += 1;
            continue;
        };
        let Some((key_raw, after_key)) = after_open.split_once('`') else {
            i += 1;
            continue;
        };
        let key = key_raw.trim().to_string();
        let after_key = after_key.trim_start();
        let (date_ts, content) = if let Some(after_paren) = after_key.strip_prefix('(') {
            if let Some((date_str, tail)) = after_paren.split_once("):") {
                (
                    parse_date_ymd(date_str).unwrap_or(0),
                    tail.trim().to_string(),
                )
            } else {
                (0, after_key.to_string())
            }
        } else {
            (0, after_key.trim_start_matches(':').trim().to_string())
        };
        i += 1;

        let mut refs = Vec::new();
        while i < lines.len() {
            let sub = lines[i].trim_end_matches('\r');
            if let Some(ref_rest) = sub.trim_start().strip_prefix("- refs:") {
                if sub.starts_with(' ') || sub.starts_with('\t') {
                    refs.extend(extract_backtick_tokens(ref_rest));
                    i += 1;
                    continue;
                }
            }
            break;
        }

        if key.is_empty() || !seen_keys.insert(key.clone()) {
            continue;
        }

        let mut metadata = serde_json::Map::new();
        metadata.insert(MNEMO_META_KEY.into(), Value::String(key.clone()));
        if !refs.is_empty() {
            metadata.insert(
                MNEMO_META_REFS.into(),
                Value::Array(refs.into_iter().map(Value::String).collect()),
            );
        }
        apply_wiki_badge(&mut metadata, badge, date_ts);

        let mut mem = Memory::new(content, MemoryType::Semantic, Vec::new());
        mem.id = synthetic_wiki_ulid(&key, date_ts);
        mem.created_at = date_ts;
        mem.metadata = metadata;
        out.push(mem);
    }
}

/// Parse a `mnemo render --wiki` directory (`decisions.md`, `dead-ends.md`,
/// `hypotheses.md`, `invariants.md`), refusing symlinks and files exceeding 64 MiB.
fn parse_wiki_dir(dir: &Path) -> Result<Vec<Memory>> {
    let mut found_any = false;
    let mut seen_keys = HashSet::new();
    let mut memories = Vec::new();

    for (filename, section) in [
        ("decisions.md", "decisions"),
        ("dead-ends.md", "dead-ends"),
        ("hypotheses.md", "hypotheses"),
    ] {
        let p = dir.join(filename);
        match std::fs::symlink_metadata(&p) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(MnemoError::Invalid(format!(
                    "brief --from-export '{}': failed to stat {}: {e}",
                    dir.display(),
                    filename
                )));
            }
            Ok(m) if m.file_type().is_symlink() => {
                return Err(MnemoError::Invalid(format!(
                    "brief --from-export '{}': refusing to follow symlink {}",
                    dir.display(),
                    filename
                )));
            }
            Ok(m) if !m.file_type().is_file() => {
                return Err(MnemoError::Invalid(format!(
                    "brief --from-export '{}': {} is not a regular file",
                    dir.display(),
                    filename
                )));
            }
            Ok(_) => {
                found_any = true;
                let label = format!("{}/{}", dir.display(), filename);
                let text = read_export_file_bounded(&p, &label)?;
                parse_wiki_section_file(&text, section, &mut seen_keys, &mut memories);
            }
        }
    }

    let inv_path = dir.join("invariants.md");
    match std::fs::symlink_metadata(&inv_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(MnemoError::Invalid(format!(
                "brief --from-export '{}': failed to stat invariants.md: {e}",
                dir.display()
            )));
        }
        Ok(m) if m.file_type().is_symlink() => {
            return Err(MnemoError::Invalid(format!(
                "brief --from-export '{}': refusing to follow symlink invariants.md",
                dir.display()
            )));
        }
        Ok(m) if !m.file_type().is_file() => {
            return Err(MnemoError::Invalid(format!(
                "brief --from-export '{}': invariants.md is not a regular file",
                dir.display()
            )));
        }
        Ok(_) => {
            found_any = true;
            let label = format!("{}/invariants.md", dir.display());
            let text = read_export_file_bounded(&inv_path, &label)?;
            parse_wiki_invariants_file(&text, &mut seen_keys, &mut memories);
        }
    }

    if !found_any {
        return Err(MnemoError::Invalid(format!(
            "brief --from-export '{}': directory contains none of decisions.md, dead-ends.md, hypotheses.md, invariants.md",
            dir.display()
        )));
    }

    Ok(memories)
}
