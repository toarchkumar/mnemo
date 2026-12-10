//! v0.26.0 (`spec.v0260` rev 2, `REV-031.3`, `REV-031.4`):
//! Store-level explicit confirmation primitives (`confirm_memory`,
//! `confirm_from_commit`), unconfirmed live-fact counting, and repo-aware
//! epistemic classification.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use ulid::Ulid;

use super::records::{ROW_HAS_TTL, ROW_KIND_FACT, ROW_SUPERSEDED};
use super::{KeySlot, Mnemo};
use crate::error::{MnemoError, Result};
use crate::memory::{
    is_tombstone, now_secs, Memory, VisibilitySet, CONFIRMED_VIA_VALUES, MNEMO_META_CONFIRMED_AT,
    MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA, MNEMO_META_EPISTEMIC, MNEMO_META_INVALID_AT,
    MNEMO_META_KIND, MNEMO_META_REFS, MNEMO_META_SUPERSEDED_BY, MNEMO_META_UPDATED_AT,
};
use crate::provenance::{
    classify_memory, is_confirmed_active, parse_commit_trailers, ConfirmOpts, EpistemicState,
};

impl Mnemo {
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

        if is_tombstone(&existing) {
            return Err(MnemoError::Invalid(format!(
                "cannot confirm tombstone record {}",
                existing.id
            )));
        }
        if existing.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
            || existing.metadata.contains_key(MNEMO_META_INVALID_AT)
        {
            return Err(MnemoError::Invalid(format!(
                "cannot confirm superseded record {} (confirm the live version instead)",
                existing.id
            )));
        }
        if let Some(kind) = existing
            .metadata
            .get(MNEMO_META_KIND)
            .and_then(Value::as_str)
        {
            return Err(MnemoError::Invalid(format!(
                "cannot confirm non-fact system record {} (kind='{kind}')",
                existing.id
            )));
        }

        // Merge existing refs + new refs (deduped, order-preserving).
        let mut merged_refs: Vec<String> = existing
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

        let now = now_secs();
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

        let mut cand = existing.clone();
        cand.metadata
            .insert(MNEMO_META_EPISTEMIC.into(), Value::String("fact".into()));
        cand.metadata
            .insert(MNEMO_META_CONFIRMED_AT.into(), Value::Number(now.into()));
        cand.metadata
            .insert(MNEMO_META_CONFIRMED_BY.into(), Value::String(actor));
        cand.metadata
            .insert(MNEMO_META_CONFIRMED_VIA.into(), Value::String(via.into()));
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
}
