//! v0.28.0 (`spec.v0280` rev 2, `REV-034.3`, `REV-036.3`):
//! Canonical external file links (`_mnemo.kind = "canonical_link"`).
//!
//! Stores pointers to external source-of-truth files (SQLite ledgers, CSV
//! tables, specs, binaries) inside `.mnemo` without duplicating their contents:
//! `(repo_rel_path, role, scope, note, size_bytes, mtime_secs, sha256_opt)`.
//!
//! Privacy & performance contracts:
//! - Refuses linking paths excluded by `.mnemoignore` / inside-brain
//!   `policy.ignore`, or escaping the workspace root via `..` or symlinks.
//! - `mnemo boot` and `mnemo link list` call [`Mnemo::canonical_links_stat`] —
//!   strictly stat-only (`< 1 ms`, ZERO file reads, ZERO hashing!).
//! - `mnemo stale` and `mnemo doctor` call [`Mnemo::canonical_links_verify`] —
//!   streaming SHA-256 in 64 KiB chunks ONLY when `(size, mtime)` changed AND
//!   file size `<= 50 MiB`; files `> 50 MiB` report `"stat-checked (>50 MiB)"`
//!   cleanly without hashing.
//! - Caveat: SQLite databases in WAL mode may modify sibling `*.db-wal` /
//!   `*.db-shm` files before checkpointing into the main `.db` file.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ulid::Ulid;

use super::records::ROW_KIND_THREAD_LINK;
use super::*;
use crate::memory::{
    MNEMO_META_INVALID_AT, MNEMO_META_KIND, MNEMO_META_SUPERSEDED_BY, MNEMO_META_SUPERSEDES,
};
use crate::policy::{path_is_ignored, resolve_candidate_paths, MnemoIgnore};

/// Reserved `_mnemo.kind` value for canonical external file links.
pub const MNEMO_META_KIND_CANONICAL_LINK: &str = "canonical_link";

/// Maximum file size (50 MiB) hashed by `mnemo link`, `mnemo stale`, and
/// `mnemo doctor`. Larger files are strictly stat-checked without hashing.
pub const CANONICAL_HASH_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Streaming SHA-256 read buffer size (64 KiB).
const STREAM_HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Stored JSON payload inside a `_mnemo.kind = "canonical_link"` record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalLinkRecord {
    /// Normalized repository-relative path (forward slashes).
    pub path: String,
    /// Link role (currently `"canonical"`).
    pub role: String,
    /// Optional logical scope (e.g., `"finance"`, `"legal"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Optional human-readable note explaining what this file is source of truth for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// File size in bytes when linked.
    pub size_bytes: u64,
    /// File modification time (unix seconds) when linked.
    pub mtime_secs: i64,
    /// Optional SHA-256 hex digest (computed at link time iff `size_bytes <= 50 MiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// Stat-only status for `mnemo boot` and `mnemo link list` (ZERO hashing!).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalLinkStatState {
    /// Target exists and `(size_bytes, mtime_secs)` match stored snapshot.
    Ok,
    /// Target exists and `size_bytes` or `mtime_secs` changed since link time.
    ChangedStat,
    /// Target file no longer exists on disk.
    Missing,
    /// Target was replaced by a symlink, escaped workspace root, or matched
    /// an active `.mnemoignore` / `policy.ignore` rule (`RB-028.2`).
    Blocked,
}

impl CanonicalLinkStatState {
    /// Short bracketed badge rendered in `mnemo boot` and `mnemo link list`.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Ok => "[canonical | ok]",
            Self::ChangedStat => "[canonical | changed (stat)]",
            Self::Missing => "[canonical | MISSING]",
            Self::Blocked => "[canonical | BLOCKED]",
        }
    }
}

/// One canonical link paired with its live stat-only status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CanonicalLinkStatus {
    /// Record ULID.
    pub id: String,
    /// Stored link metadata.
    pub link: CanonicalLinkRecord,
    /// Live stat-only state.
    pub state: CanonicalLinkStatState,
}

/// Verified status for `mnemo stale` and `mnemo doctor` (stream-hashes only
/// when `(size, mtime)` changed AND `size <= 50 MiB`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum CanonicalLinkVerifyState {
    /// Unchanged (either `(size, mtime)` unchanged or SHA-256 matched).
    Ok,
    /// File bytes changed (verified by 64 KiB chunked SHA-256).
    ChangedHash {
        /// Stored SHA-256 digest when linked (if previously hashed).
        old_sha256: Option<String>,
        /// Live SHA-256 digest.
        new_sha256: String,
    },
    /// `(size, mtime)` changed on a file exceeding 50 MiB (stat-checked only).
    StatChangedLarge {
        /// Current file size in bytes.
        size_bytes: u64,
    },
    /// File is missing on disk.
    Missing,
    /// Target was replaced by a symlink, escaped workspace root, or matched an
    /// active `.mnemoignore` / `policy.ignore` rule (`RB-028.2`) — NEVER hashed.
    Blocked {
        /// Reason the target was refused (never exposes external file contents/hashes).
        reason: String,
    },
}

/// One canonical link paired with its verified status (`mnemo stale` / `doctor`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CanonicalLinkCheck {
    /// Record ULID.
    pub id: String,
    /// Stored link metadata.
    pub link: CanonicalLinkRecord,
    /// Verified check result.
    pub state: CanonicalLinkVerifyState,
}

fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Return `true` if any component along `rel_path` under `root` (including
/// intermediate directories and the leaf) is a symlink (`RB-028.2`).
fn has_symlink_component(root: &Path, rel_path: &str) -> bool {
    let mut cur = root.to_path_buf();
    for comp in Path::new(rel_path).components() {
        match comp {
            std::path::Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        return true;
                    }
                }
            }
            std::path::Component::CurDir => {}
            _ => return true,
        }
    }
    false
}

/// Re-validate containment, non-symlink leaf/ancestors, and ignore rules BEFORE
/// stating or stream-hashing a canonical link (`RB-028.2`).
fn check_link_target_safe(
    root: &Path,
    rel_path: &str,
    policy: &crate::policy::PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
) -> Option<String> {
    let resolved = resolve_candidate_paths(Some(root), rel_path);
    if resolved.escaped_root || resolved.in_root_escaped {
        return Some("escaped workspace root".into());
    }
    if has_symlink_component(root, rel_path) {
        return Some("symlink swap refused".into());
    }
    if let Some(rule) = path_is_ignored(policy, ws_ignore, Some(root), rel_path) {
        return Some(format!("ignored by {rule}"));
    }
    None
}

/// Stream-hash `path` with SHA-256 in 64 KiB chunks (bounded RAM regardless of file size).
pub(crate) fn stream_sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_HASH_CHUNK_BYTES];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

impl Mnemo {
    /// Create or update a canonical external file link (`_mnemo.kind =
    /// "canonical_link"`), refusing `.mnemoignore` / inside-brain
    /// `policy.ignore` paths and `..` / symlink escapes outside `repo_root`.
    ///
    /// Computes streaming SHA-256 in 64 KiB chunks iff `size_bytes <= 50 MiB`;
    /// larger files store `sha256: None`.
    pub fn link_canonical(
        &mut self,
        raw_path: &str,
        role: &str,
        scope: Option<&str>,
        note: Option<&str>,
    ) -> Result<(Ulid, CanonicalLinkRecord)> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let role_clean = role.trim().to_ascii_lowercase();
        if role_clean != "canonical" {
            return Err(MnemoError::Invalid(format!(
                "link: unsupported --role '{role}'; expected 'canonical'"
            )));
        }
        let trimmed_path = raw_path.trim();
        if trimmed_path.is_empty() {
            return Err(MnemoError::Invalid("link: path must not be empty".into()));
        }
        let scope_clean = match scope {
            Some(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return Err(MnemoError::Invalid(
                        "link: --scope must not be empty".into(),
                    ));
                }
                crate::memory::check_caller_key(
                    crate::memory::MNEMO_META_PIN_SCOPE,
                    &Value::String(t.to_string()),
                )
                .map_err(MnemoError::Invalid)?;
                Some(t.to_string())
            }
            None => None,
        };
        let note_clean = note
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.len() > 512 {
                    Err(MnemoError::Invalid(
                        "link: --note must be <= 512 bytes".into(),
                    ))
                } else {
                    Ok(s.to_string())
                }
            })
            .transpose()?;

        let root = self
            .workspace_root
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| {
                MnemoError::Invalid("link: cannot determine workspace root directory".into())
            })?;

        // 1. Containment: refuse `..` traversal or symlink targets escaping workspace root!
        let resolved = resolve_candidate_paths(Some(&root), trimmed_path);
        if resolved.escaped_root || resolved.in_root_escaped {
            return Err(MnemoError::Invalid(format!(
                "link refused: path '{trimmed_path}' escapes workspace root via '..' or symlink"
            )));
        }
        let Some(rel_path) = resolved.candidates.first().cloned() else {
            return Err(MnemoError::Invalid(format!(
                "link refused: invalid path '{trimmed_path}'"
            )));
        };
        if has_symlink_component(&root, &rel_path) {
            return Err(MnemoError::Invalid(format!(
                "link refused: path '{trimmed_path}' traverses or names a symlink"
            )));
        }

        // 2. Privacy policy & root-only `.mnemoignore` check (testing BOTH raw & symlink targets).
        let policy = self.privacy_policy()?;
        let ws_ignore = MnemoIgnore::load_root(&root);
        if let Some(rule) = path_is_ignored(&policy, &ws_ignore, Some(&root), trimmed_path) {
            return Err(MnemoError::Invalid(format!(
                "link refused by privacy policy: '{trimmed_path}' matches ignored path rule ({rule})"
            )));
        }

        // 3. Enforce text policy on `--note` if provided (never smuggle PII/secrets into note).
        let note_clean = match note_clean {
            Some(n) => Some(self.enforce_text_for_write(&n, None)?),
            None => None,
        };

        // 4. Stat target file and optionally stream-hash if <= 50 MiB.
        let abs_path = root.join(&rel_path);
        let meta = std::fs::metadata(&abs_path).map_err(|e| {
            MnemoError::Invalid(format!("link: cannot stat '{}': {e}", abs_path.display()))
        })?;
        if !meta.is_file() {
            return Err(MnemoError::Invalid(format!(
                "link: '{}' is not a regular file",
                rel_path
            )));
        }
        let size_bytes = meta.len();
        let mtime = mtime_secs(&meta);
        let sha256 = if size_bytes <= CANONICAL_HASH_MAX_BYTES {
            Some(stream_sha256_file(&abs_path).map_err(|e| {
                MnemoError::Invalid(format!("link: cannot hash '{}': {e}", abs_path.display()))
            })?)
        } else {
            None
        };

        let link_rec = CanonicalLinkRecord {
            path: rel_path.clone(),
            role: role_clean,
            scope: scope_clean,
            note: note_clean,
            size_bytes,
            mtime_secs: mtime,
            sha256,
        };
        let body = serde_json::to_string(&link_rec)
            .map_err(|e| MnemoError::Serialize(format!("canonical link serialize: {e}")))?;

        // Supersede any existing live canonical_link record for the same normalized path.
        let prev_live = self.find_live_canonical_links_for_path(&rel_path)?;

        let v = self.sentinel_vector();
        let mut rec = Memory::new(body, MemoryType::Procedural, v)
            .with_scope(Scope::Shared)
            .with_importance(0.1);
        rec.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_CANONICAL_LINK.into()),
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
        Ok((new_id, link_rec))
    }

    /// Remove a live canonical external link by repo-relative path or record ULID.
    pub fn unlink_canonical(&mut self, path_or_id: &str) -> Result<usize> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let target = path_or_id.trim();
        if target.is_empty() {
            return Err(MnemoError::Invalid(
                "link remove: path or ULID must not be empty".into(),
            ));
        }
        if let Ok(ulid) = Ulid::from_string(target) {
            let m = self.get(&ulid)?;
            if meta_str(&m, MNEMO_META_KIND) != Some(MNEMO_META_KIND_CANONICAL_LINK) {
                return Err(MnemoError::Invalid(format!(
                    "link remove: {target} is not a canonical link record"
                )));
            }
            self.delete(&ulid)?;
            return Ok(1);
        }

        let norm_target = target
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string();
        let matches = self.find_live_canonical_links_for_path(&norm_target)?;
        if matches.is_empty() {
            return Err(MnemoError::NotFound(format!(
                "canonical link '{norm_target}'"
            )));
        }
        let count = matches.len();
        for m in matches {
            self.delete(&m.id)?;
        }
        Ok(count)
    }

    fn load_all_live_canonical_links(&mut self) -> Result<Vec<(Ulid, CanonicalLinkRecord)>> {
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == ROW_KIND_THREAD_LINK))
            .cloned()
            .collect();
        let mut out = Vec::new();
        for e in candidates {
            let m = self.read_memory_meta(&e)?;
            if meta_str(&m, MNEMO_META_KIND) != Some(MNEMO_META_KIND_CANONICAL_LINK) {
                continue;
            }
            if m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY) {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<CanonicalLinkRecord>(&m.content) {
                out.push((m.id, rec));
            }
        }
        out.sort_by(|a, b| {
            a.1.scope
                .as_deref()
                .unwrap_or("")
                .cmp(b.1.scope.as_deref().unwrap_or(""))
                .then_with(|| a.1.path.cmp(&b.1.path))
                .then_with(|| a.0.cmp(&b.0))
        });
        Ok(out)
    }

    fn find_live_canonical_links_for_path(&mut self, norm_path: &str) -> Result<Vec<Memory>> {
        let candidates: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == ROW_KIND_THREAD_LINK))
            .cloned()
            .collect();
        let mut found = Vec::new();
        for e in candidates {
            let m = self.read_memory(&e)?;
            if meta_str(&m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_CANONICAL_LINK)
                && !m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
            {
                if let Ok(rec) = serde_json::from_str::<CanonicalLinkRecord>(&m.content) {
                    if rec.path == norm_path {
                        found.push(m);
                    }
                }
            }
        }
        found.sort_by_key(|m| (m.created_at, m.id));
        Ok(found)
    }

    /// Strictly **stat-only** status check of canonical external file links
    /// (`< 1 ms`, ZERO file reads, ZERO hashing) — used by `mnemo boot` and
    /// `mnemo link list`.
    pub fn canonical_links_stat(
        &mut self,
        scope: Option<&str>,
    ) -> Result<Vec<CanonicalLinkStatus>> {
        let scope_filter = scope.map(str::trim).filter(|s| !s.is_empty());
        let root = self
            .workspace_root
            .clone()
            .or_else(|| std::env::current_dir().ok());
        let policy = self.privacy_policy()?;
        let ws_ignore = root
            .as_deref()
            .map(MnemoIgnore::load_root)
            .unwrap_or_default();
        let links = self.load_all_live_canonical_links()?;
        let mut out = Vec::new();
        for (id, link) in links {
            if let Some(want) = scope_filter {
                if link.scope.as_deref() != Some(want) {
                    continue;
                }
            }
            let state = match root.as_deref() {
                Some(r) => {
                    if check_link_target_safe(r, &link.path, &policy, &ws_ignore).is_some() {
                        CanonicalLinkStatState::Blocked
                    } else {
                        match std::fs::symlink_metadata(r.join(&link.path)) {
                            Ok(meta) if meta.is_file() => {
                                if meta.len() == link.size_bytes
                                    && mtime_secs(&meta) == link.mtime_secs
                                {
                                    CanonicalLinkStatState::Ok
                                } else {
                                    CanonicalLinkStatState::ChangedStat
                                }
                            }
                            _ => CanonicalLinkStatState::Missing,
                        }
                    }
                }
                None => CanonicalLinkStatState::Missing,
            };
            out.push(CanonicalLinkStatus {
                id: id.to_string(),
                link,
                state,
            });
        }
        Ok(out)
    }

    /// Verified check of canonical external file links for `mnemo stale` and
    /// `mnemo doctor`:
    /// - Symlink swap / escape / ignored -> `Blocked` (ZERO stat/hashing!)
    /// - Missing -> `Missing`
    /// - `(size, mtime)` unchanged -> `Ok` (ZERO hashing!)
    /// - `(size, mtime)` changed AND `size <= 50 MiB` -> 64 KiB streaming
    ///   SHA-256 (`Ok` if digest matches stored digest, else `ChangedHash`)
    /// - `(size, mtime)` changed AND `size > 50 MiB` -> `StatChangedLarge`
    ///   (`"stat-checked (>50 MiB)"`) cleanly WITHOUT hashing!
    pub fn canonical_links_verify(&mut self) -> Result<Vec<CanonicalLinkCheck>> {
        let root = self
            .workspace_root
            .clone()
            .or_else(|| std::env::current_dir().ok());
        let policy = self.privacy_policy()?;
        let ws_ignore = root
            .as_deref()
            .map(MnemoIgnore::load_root)
            .unwrap_or_default();
        let links = self.load_all_live_canonical_links()?;
        let mut out = Vec::new();
        for (id, link) in links {
            let state = match root.as_deref() {
                Some(r) => {
                    if let Some(reason) = check_link_target_safe(r, &link.path, &policy, &ws_ignore)
                    {
                        CanonicalLinkVerifyState::Blocked { reason }
                    } else {
                        let abs = r.join(&link.path);
                        match std::fs::symlink_metadata(&abs) {
                            Ok(meta) if meta.is_file() => {
                                let sz = meta.len();
                                let mt = mtime_secs(&meta);
                                if sz == link.size_bytes && mt == link.mtime_secs {
                                    CanonicalLinkVerifyState::Ok
                                } else if sz > CANONICAL_HASH_MAX_BYTES {
                                    CanonicalLinkVerifyState::StatChangedLarge { size_bytes: sz }
                                } else {
                                    match stream_sha256_file(&abs) {
                                        Ok(live_sha) => {
                                            if link.sha256.as_deref() == Some(live_sha.as_str()) {
                                                CanonicalLinkVerifyState::Ok
                                            } else {
                                                CanonicalLinkVerifyState::ChangedHash {
                                                    old_sha256: link.sha256.clone(),
                                                    new_sha256: live_sha,
                                                }
                                            }
                                        }
                                        Err(_) => CanonicalLinkVerifyState::Missing,
                                    }
                                }
                            }
                            _ => CanonicalLinkVerifyState::Missing,
                        }
                    }
                }
                None => CanonicalLinkVerifyState::Missing,
            };
            out.push(CanonicalLinkCheck {
                id: id.to_string(),
                link,
                state,
            });
        }
        Ok(out)
    }
}
