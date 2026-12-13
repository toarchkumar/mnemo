//! v0.28.0 (`spec.v0280` rev 2, `REV-034.2`, `REV-036.2`):
//! Inside-brain privacy policy (`_mnemo.kind = "policy"`, key `policy.privacy`),
//! store-level tamper guard, write-path secret/PII/custom-pattern enforcement,
//! and root-only `.mnemoignore` + symlink containment on `--ref` paths.

use std::path::{Path, PathBuf};

use serde_json::Value;
use ulid::Ulid;

use super::records::ROW_KIND_THREAD_LINK;
use super::*;
use crate::memory::{
    MNEMO_META_KEY, MNEMO_META_KIND, MNEMO_META_MERGE_CONFLICT, MNEMO_META_REFS,
    MNEMO_META_SUPERSEDED_BY, MNEMO_META_SUPERSEDES,
};
use crate::policy::{
    is_reserved_policy_key, path_is_ignored, MnemoIgnore, PolicyMode, PolicyPreset, PrivacyPolicy,
    MNEMO_META_KIND_POLICY, POLICY_PRIVACY_KEY,
};

/// Whether `m` is an engine policy record (`_mnemo.kind == "policy"` or
/// `_mnemo.key` in the reserved `policy.*` namespace).
pub(super) fn is_policy_memory(m: &Memory) -> bool {
    meta_str(m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_POLICY)
        || meta_str(m, MNEMO_META_KEY).is_some_and(is_reserved_policy_key)
}

/// Store-level tamper guard: normal memory write/update/delete/commit APIs
/// MUST NEVER create, modify, supersede, or delete `policy.*` keys or
/// `_mnemo.kind = "policy"` records. Only [`Mnemo::set_policy`] /
/// [`Mnemo::clear_policy`] may mutate privacy policy.
pub(super) fn check_not_policy_record(m: &Memory, key_arg: Option<&str>, op: &str) -> Result<()> {
    if key_arg.is_some_and(is_reserved_policy_key) {
        return Err(MnemoError::Invalid(format!(
            "{op}: key namespace 'policy.*' is reserved for inside-brain privacy policy; \
             use `mnemo policy` (or Mnemo::set_policy) instead"
        )));
    }
    if is_policy_memory(m) {
        return Err(MnemoError::Invalid(format!(
            "{op}: inside-brain policy records cannot be modified or deleted through normal \
             memory APIs; use `mnemo policy` (or Mnemo::set_policy) instead"
        )));
    }
    Ok(())
}

/// Extract a candidate filesystem path from a `--ref` string for ignore checks.
/// Skips non-file URI schemes (`http:`, `https:`, `git:`, `pr:`, `doc:`, etc.)
/// while preserving `file:`, relative paths, `..` traversal, and absolute paths.
pub(crate) fn extract_ref_path_for_policy(raw: &str) -> Option<&str> {
    let r = raw.trim();
    if r.is_empty() || r.starts_with(':') {
        return None;
    }
    let (is_file_scheme, mut path) = if let Some(rest) = r.strip_prefix("file:") {
        (true, rest.trim())
    } else if let Some((scheme, after)) = r.split_once(':') {
        let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let is_line_range = |s: &str| {
            if let Some((a, b)) = s.split_once('-') {
                is_digits(a) && is_digits(b)
            } else {
                is_digits(s)
            }
        };
        let is_line_col = |s: &str| {
            if let Some((a, b)) = s.split_once(':') {
                is_line_range(a) && is_digits(b)
            } else {
                is_line_range(s)
            }
        };
        let looks_like_scheme = !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.' | b'_'));
        let root_file_with_line = scheme.contains('.') && is_line_col(after);
        // Allow Windows drive letters like `C:\...` to be inspected, skip `https:`, `git:`, etc.
        let win_drive = scheme.len() == 1
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && (after.starts_with('/') || after.starts_with('\\'));
        if looks_like_scheme && !root_file_with_line && !win_drive {
            return None;
        }
        (false, r)
    } else {
        (false, r)
    };

    if let Some((before, _)) = path.split_once('#') {
        path = before;
    }
    // Strip trailing `:line[:col]` when present.
    if let Some((head, tail)) = path.rsplit_once(':') {
        let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if is_digits(tail) && !head.is_empty() {
            if let Some((head2, mid)) = head.rsplit_once(':') {
                if !head2.is_empty() && is_digits(mid) {
                    path = head2;
                } else {
                    path = head;
                }
            } else {
                path = head;
            }
        }
    }
    if is_file_scheme {
        if let Some((before, rev)) = path.rsplit_once('@') {
            if !before.is_empty() && !rev.is_empty() && !rev.contains('/') && !rev.contains('\\') {
                path = before;
            }
        }
    }
    if path.is_empty() {
        return None;
    }
    // Keep refs that look like paths (contain `/`, `\`, `.`, or explicit `file:` scheme).
    if is_file_scheme
        || path.contains('/')
        || path.contains('\\')
        || path.starts_with('.')
        || path.contains('.')
    {
        Some(path)
    } else {
        None
    }
}

pub(crate) fn evaluate_json_strings(
    policy: &PrivacyPolicy,
    val: &mut Value,
) -> std::result::Result<(), Vec<&'static str>> {
    match val {
        Value::String(s) => {
            let out = policy.evaluate_text(s);
            if !out.rejected_classes.is_empty() {
                return Err(out.rejected_classes);
            }
            if out.redacted_count > 0 {
                *s = out.text;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                evaluate_json_strings(policy, item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (_, v) in map.iter_mut() {
                evaluate_json_strings(policy, v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

impl Mnemo {
    /// Attach the workspace/repository root to this handle so write paths
    /// (`remember`, `remember_keyed`, `update`, `commit_deltas`, `confirm`)
    /// enforce `union(brain_policy.ignore, <root>/.mnemoignore)` with symlink
    /// and `..` traversal containment (`REV-036.2`). Per-handle, not persisted.
    pub fn set_workspace_root(&mut self, root: Option<PathBuf>) {
        self.workspace_root = root;
    }

    /// The workspace/repository root attached to this handle, if any.
    pub fn workspace_root(&self) -> Option<&Path> {
        self.workspace_root.as_deref()
    }

    /// Return the active inside-brain [`PrivacyPolicy`] together with a
    /// boolean indicating whether a sync/merge conflict on `policy.privacy` is
    /// currently unresolved (`REV-036.2`).
    ///
    /// Fail-closed behavior: if multiple live `policy.privacy` records exist
    /// (for example after concurrent replica sync) or if a merged record
    /// carries `_mnemo.merge_conflict`, the returned policy is the strictest
    /// union across all live records and the conflict flag is `true`.
    /// Existing brains without a `policy.privacy` record return
    /// `(PrivacyPolicy::default(), false)`.
    pub fn privacy_policy_report(&mut self) -> Result<(PrivacyPolicy, bool)> {
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == ROW_KIND_THREAD_LINK))
            .cloned()
            .collect();

        let mut live: Vec<(PrivacyPolicy, bool)> = Vec::new();
        for e in candidates {
            let m = self.read_memory_meta(&e)?;
            if meta_str(&m, MNEMO_META_KIND) != Some(MNEMO_META_KIND_POLICY) {
                continue;
            }
            if meta_str(&m, MNEMO_META_KEY) != Some(POLICY_PRIVACY_KEY) {
                continue;
            }
            if m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY) {
                continue;
            }
            let flagged = m.metadata.contains_key(MNEMO_META_MERGE_CONFLICT);
            match serde_json::from_str::<PrivacyPolicy>(&m.content) {
                Ok(p) => live.push((p, flagged)),
                Err(_) => {
                    // Fail closed if a policy record is corrupt/unparseable.
                    live.push((PolicyPreset::Strict.build(), true));
                }
            }
        }

        if live.is_empty() {
            return Ok((PrivacyPolicy::default(), false));
        }
        let mut merged = live[0].0.clone();
        let mut has_conflict = live[0].1 || live.len() > 1;
        for (p, flagged) in live.into_iter().skip(1) {
            merged = merged.merge_strictest(&p);
            if flagged {
                has_conflict = true;
            }
        }
        Ok((merged, has_conflict))
    }

    /// Return the active inside-brain [`PrivacyPolicy`] (strictest union if
    /// conflicted; default off/empty when unset).
    pub fn privacy_policy(&mut self) -> Result<PrivacyPolicy> {
        Ok(self.privacy_policy_report()?.0)
    }

    /// Persist a new inside-brain [`PrivacyPolicy`] under `_mnemo.kind =
    /// "policy"` and `_mnemo.key = "policy.privacy"`.
    ///
    /// Supersedes all previously live `policy.privacy` records (resolving any
    /// prior sync/merge conflict cleanly). This is the sole mutating store API
    /// for `policy.privacy`.
    pub fn set_policy(&mut self, policy: PrivacyPolicy) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let policy = policy.normalized_and_validated()?;
        let body = serde_json::to_string(&policy)
            .map_err(|e| MnemoError::Serialize(format!("policy serialize: {e}")))?;

        // Collect every currently live `policy.privacy` record to supersede.
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == ROW_KIND_THREAD_LINK))
            .cloned()
            .collect();
        let mut prev_live: Vec<Memory> = Vec::new();
        for e in candidates {
            let m = self.read_memory(&e)?;
            if meta_str(&m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_POLICY)
                && meta_str(&m, MNEMO_META_KEY) == Some(POLICY_PRIVACY_KEY)
                && !m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
            {
                prev_live.push(m);
            }
        }
        prev_live.sort_by_key(|m| (m.created_at, m.id));

        let v = self.sentinel_vector();
        let mut rec = Memory::new(body, MemoryType::Procedural, v)
            .with_scope(Scope::Shared)
            .with_importance(0.1);
        rec.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_POLICY.into()),
        );
        rec.metadata.insert(
            MNEMO_META_KEY.into(),
            Value::String(POLICY_PRIVACY_KEY.into()),
        );
        if let Some(last) = prev_live.last() {
            rec.metadata.insert(
                MNEMO_META_SUPERSEDES.into(),
                Value::String(last.id.to_string()),
            );
        }
        self.fresh_id(&mut rec);
        let now = rec.created_at;
        let new_id = self.put(rec)?;

        for mut old in prev_live {
            old.metadata.insert(
                MNEMO_META_SUPERSEDED_BY.into(),
                Value::String(new_id.to_string()),
            );
            old.metadata
                .insert(MNEMO_META_INVALID_AT.into(), Value::Number(now.into()));
            self.put(old)?;
        }
        Ok(new_id)
    }

    /// Clear the inside-brain privacy policy back to default (all modes off,
    /// empty lists), superseding any prior `policy.privacy` record.
    pub fn clear_policy(&mut self) -> Result<Ulid> {
        self.set_policy(PrivacyPolicy::default())
    }

    /// Compute effective policy for writes, optionally combining with an extra
    /// stricter policy (used by [`crate::BrainSet`] `:rw` writes to enforce
    /// union-strictest across primary + target brain).
    pub(crate) fn effective_write_policy(
        &mut self,
        extra: Option<&PrivacyPolicy>,
    ) -> Result<PrivacyPolicy> {
        let own = self.privacy_policy()?;
        Ok(match extra {
            Some(other) => own.merge_strictest(other),
            None => own,
        })
    }

    /// Enforce text-level privacy policy (`secrets`, `pii`, `custom_patterns`)
    /// on raw content BEFORE embedding (so rejected content is never embedded
    /// and redacted content is embedded post-redaction).
    pub fn enforce_text_for_write(
        &mut self,
        text: &str,
        extra: Option<&PrivacyPolicy>,
    ) -> Result<String> {
        let policy = self.effective_write_policy(extra)?;
        if !policy.has_text_rules() {
            return Ok(text.to_string());
        }
        let out = policy.evaluate_text(text);
        if !out.rejected_classes.is_empty() {
            return Err(PrivacyPolicy::format_reject_error(&out.rejected_classes));
        }
        Ok(out.text)
    }

    /// Enforce `union(effective_policy.ignore, workspace_.mnemoignore)` on a
    /// slice of `--ref` strings (`remember`, `commit_deltas`, `confirm`).
    pub(super) fn enforce_refs_ignore_with_policy(
        &self,
        refs: &[String],
        policy: &PrivacyPolicy,
    ) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let ws_ignore = match self.workspace_root.as_deref() {
            Some(root) => MnemoIgnore::load_root(root),
            None => MnemoIgnore::default(),
        };
        if policy.ignore.is_empty() && ws_ignore.is_empty() {
            return Ok(());
        }
        for raw in refs {
            let Some(path_part) = extract_ref_path_for_policy(raw) else {
                continue;
            };
            if let Some(rule) = path_is_ignored(
                policy,
                &ws_ignore,
                self.workspace_root.as_deref(),
                path_part,
            ) {
                return Err(MnemoError::Invalid(format!(
                    "write rejected by privacy policy: ref '{raw}' matches ignored path rule ({rule})"
                )));
            }
        }
        Ok(())
    }

    /// Enforce `union(brain_policy.ignore, workspace_.mnemoignore)` on `--ref`
    /// strings for `confirm_memory`.
    pub(super) fn enforce_refs_ignore(&mut self, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        let policy = self.privacy_policy()?;
        self.enforce_refs_ignore_with_policy(refs, &policy)
    }

    /// Enforce inside-brain privacy policy + workspace `.mnemoignore` on a
    /// candidate [`Memory`] right before persisting.
    ///
    /// - Under `PolicyMode::Reject`, fails with class-name-only error (NEVER
    ///   echoing matched secrets/PII).
    /// - Under `PolicyMode::Redact`, rewrites matched spans in `memory.content`
    ///   and user metadata strings in-place to `[redacted: <class>]`.
    /// - Rejects any `_mnemo.refs` path matching `union(brain_policy.ignore,
    ///   workspace_.mnemoignore)` (including symlink targets and `..` escapes).
    pub(crate) fn enforce_write_policy(
        &mut self,
        memory: &mut Memory,
        extra: Option<&PrivacyPolicy>,
    ) -> Result<()> {
        let policy = self.effective_write_policy(extra)?;

        // 1. Check `_mnemo.refs` against union(policy.ignore, workspace_.mnemoignore).
        if let Some(arr) = memory
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
        {
            let refs: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            self.enforce_refs_ignore_with_policy(&refs, &policy)?;
        }

        if !policy.has_text_rules() {
            return Ok(());
        }

        // 2. Check / redact content.
        let out = policy.evaluate_text(&memory.content);
        if !out.rejected_classes.is_empty() {
            return Err(PrivacyPolicy::format_reject_error(&out.rejected_classes));
        }
        if out.redacted_count > 0 {
            memory.content = out.text;
        }

        // 3. Check / redact user metadata strings (never touch `_mnemo.*` engine keys).
        for (k, v) in memory.metadata.iter_mut() {
            if k.starts_with(crate::memory::MNEMO_META_NS) {
                continue;
            }
            if let Err(classes) = evaluate_json_strings(&policy, v) {
                return Err(PrivacyPolicy::format_reject_error(&classes));
            }
        }

        Ok(())
    }

    /// Public helper for `BrainSet` `:rw` writes enforcing an extra policy
    /// (union-strictest of primary + target brain) on `remember`.
    pub fn remember_with_extra_policy(
        &mut self,
        mut memory: Memory,
        extra: &PrivacyPolicy,
    ) -> Result<Ulid> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        check_not_policy_record(&memory, None, "remember")?;
        self.check_caller_metadata(&memory)?;
        self.enforce_write_policy(&mut memory, Some(extra))?;
        self.put(memory)
    }

    /// Public helper for `BrainSet` `:rw` writes enforcing an extra policy
    /// (union-strictest of primary + target brain) on `remember_keyed`.
    pub fn remember_keyed_with_extra_policy(
        &mut self,
        mut memory: Memory,
        key: &str,
        extra: &PrivacyPolicy,
    ) -> Result<(Ulid, WriteOutcome)> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        check_not_policy_record(&memory, Some(key), "remember_keyed")?;
        self.enforce_write_policy(&mut memory, Some(extra))?;
        self.remember_keyed(memory, key)
    }

    /// Inspect live memories for audit reporting in `mnemo doctor`: returns
    /// counts of existing live fact records matching active text rules or
    /// ignored `--ref` paths (NEVER returning matched text!).
    pub(super) fn audit_policy_violations(
        &mut self,
        policy: &PrivacyPolicy,
    ) -> Result<(usize, usize)> {
        let ws_ignore = match self.workspace_root.as_deref() {
            Some(root) => MnemoIgnore::load_root(root),
            None => MnemoIgnore::default(),
        };
        let check_text = policy.has_text_rules();
        let check_ignore = !policy.ignore.is_empty() || !ws_ignore.is_empty();
        if !check_text && !check_ignore {
            return Ok((0, 0));
        }
        // Build an audit-mode policy where any active mode (Redact or Reject)
        // detects hits without mutating stored records.
        let audit_policy = PrivacyPolicy {
            secrets: if policy.secrets != PolicyMode::Off {
                PolicyMode::Reject
            } else {
                PolicyMode::Off
            },
            pii: if policy.pii != PolicyMode::Off {
                PolicyMode::Reject
            } else {
                PolicyMode::Off
            },
            custom_mode: if policy.custom_mode != PolicyMode::Off {
                PolicyMode::Reject
            } else {
                PolicyMode::Off
            },
            custom_patterns: policy.custom_patterns.clone(),
            ignore: policy.ignore.clone(),
            protect_read_only: policy.protect_read_only.clone(),
        };

        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| {
                !e.deleted
                    && e.v9.is_none_or(|r| {
                        r.kind == super::records::ROW_KIND_FACT
                            || r.kind == super::records::ROW_KIND_ESSENCE
                    })
            })
            .cloned()
            .collect();

        let mut text_hits = 0usize;
        let mut ignore_hits = 0usize;
        for e in entries {
            let m = self.read_memory_meta(&e)?;
            if m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || meta_str(&m, MNEMO_META_KIND)
                    .is_some_and(|k| k != crate::memory::MNEMO_META_KIND_ESSENCE)
                || is_manifest(&m)
            {
                continue;
            }
            if check_text
                && !audit_policy
                    .evaluate_text(&m.content)
                    .rejected_classes
                    .is_empty()
            {
                text_hits += 1;
            }
            if check_ignore {
                if let Some(arr) = m.metadata.get(MNEMO_META_REFS).and_then(Value::as_array) {
                    let hit = arr.iter().filter_map(Value::as_str).any(|raw| {
                        extract_ref_path_for_policy(raw).is_some_and(|p| {
                            path_is_ignored(
                                &audit_policy,
                                &ws_ignore,
                                self.workspace_root.as_deref(),
                                p,
                            )
                            .is_some()
                        })
                    });
                    if hit {
                        ignore_hits += 1;
                    }
                }
            }
        }
        Ok((text_hits, ignore_hits))
    }
}
