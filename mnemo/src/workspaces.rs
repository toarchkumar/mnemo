//! Machine-local workspace-to-brain registry (`~/.mnemo/workspaces.json`),
//! cloud-synced folder classification, and safe parent-directory creation.
//!
//! Normal local Git repos (`.git/mnemo/project.mnemo`) and local non-git
//! workspaces (`.mnemo/project.mnemo`) keep zero entries here. Entries are
//! written only when a user binds a dedicated local brain path via
//! `mnemo onboard --brain <PATH>`, moves a brain via `mnemo brain move <DEST>`,
//! or runs `mnemo onboard` inside a cloud-synced folder (iCloud Drive,
//! File Provider CloudStorage, or macOS `~/Desktop` / `~/Documents` without
//! `*.nosync`).
//!
//! Security invariants:
//! - Never write redirect/pointer files inside any workspace directory.
//! - Refuse symlinks on `~/.mnemo`, `~/.mnemo/workspaces.json`, and bound
//!   brain paths.
//! - Block `$HOME` and filesystem roots (`/`, `C:\`) as workspace keys on
//!   both write and read.
//! - Never `chmod` an existing user-owned parent directory (such as `~/Brains`
//!   or `$HOME`); enforce mode `0700` only on directories `mnemo` itself
//!   creates and `0600` on `workspaces.json`.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

/// Registry filename inside `~/.mnemo/`.
pub const WORKSPACES_FILE: &str = "workspaces.json";
/// Environment variable overriding the default local brain directory for
/// cloud-synced workspaces (`default_brain_dir` fallback).
pub const BRAIN_DIR_ENV: &str = "MNEMO_BRAIN_DIR";
/// Default subdirectory inside `~/.mnemo/` for auto-placed local brains.
pub const BRAINS_SUBDIR: &str = "brains";
/// Current schema version for `workspaces.json`.
pub const REGISTRY_VERSION: u32 = 1;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Machine-local workspace registry stored at `~/.mnemo/workspaces.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRegistry {
    /// Schema version (currently `1`).
    pub version: u32,
    /// Optional default local directory for auto-placed brains when
    /// `MNEMO_BRAIN_DIR` is not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_brain_dir: Option<String>,
    /// Canonical workspace root -> canonical brain file path.
    #[serde(default)]
    pub workspaces: BTreeMap<String, String>,
}

impl Default for WorkspaceRegistry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            default_brain_dir: None,
            workspaces: BTreeMap::new(),
        }
    }
}

/// Diagnostic state for a single entry in `~/.mnemo/workspaces.json`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WorkspaceBindingState {
    /// Both workspace directory and brain file exist with no conflict.
    Ok,
    /// One or both bound paths no longer exist on disk.
    Stale {
        /// True when the bound workspace directory is missing.
        missing_workspace: bool,
        /// True when the bound brain file is missing.
        missing_brain: bool,
    },
    /// Workspace key resolves to `$HOME` or a filesystem root (blocked).
    BlockedHomeOrRoot,
    /// Bound brain path or its parent directory is a symbolic link.
    Symlink {
        /// Explanation of the refused symlink.
        reason: String,
    },
    /// Workspace has BOTH a `workspaces.json` binding and an in-workspace brain.
    DualBrainConflict {
        /// Path to the conflicting in-workspace brain file.
        in_workspace_brain: String,
    },
}

/// Inspected entry from `~/.mnemo/workspaces.json` for `workspaces list` and `doctor`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct WorkspaceEntryStatus {
    /// Bound workspace root path.
    pub workspace: String,
    /// Bound brain file path.
    pub brain: String,
    /// Current health state of the binding.
    #[serde(flatten)]
    pub state: WorkspaceBindingState,
}

/// Entry removed (or candidate for removal) by [`prune`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrunedEntry {
    /// Pruned workspace root path.
    pub workspace: String,
    /// Pruned brain file path.
    pub brain: String,
    /// Reason the entry was considered stale.
    pub reason: String,
}

/// Drop Windows' `\\?\` verbatim prefix for paths under 260 characters so
/// canonicalized paths compare cleanly and print naturally.
pub fn plain_path(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.len() < 260 && rest.as_bytes().get(1) == Some(&b':') => {
            PathBuf::from(rest)
        }
        _ => p,
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    out
}

/// Canonicalize `path` even if its leaf (or missing parent directories) does not
/// exist yet by canonicalizing the nearest existing ancestor and joining the
/// remaining normalized components.
pub fn canonicalize_allowing_missing(path: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(path) {
        return plain_path(c);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let norm = lexical_normalize(&abs);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = norm.as_path();
    loop {
        if let Ok(c) = std::fs::canonicalize(cur) {
            let mut base = plain_path(c);
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return base;
        }
        match (cur.file_name(), cur.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return norm,
        }
    }
}

/// Current user's home directory (`HOME` or `USERPROFILE`).
pub fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "can't find the home directory (HOME isn't set)".to_string())
}

/// Expand leading `~`, `~/`, or `~\` against the current user's home directory.
pub fn expand_tilde(raw: &Path) -> Result<PathBuf, String> {
    let s = raw.to_string_lossy();
    if s == "~" {
        home_dir()
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        Ok(home_dir()?.join(rest))
    } else {
        Ok(raw.to_path_buf())
    }
}

/// Path to `~/.mnemo`.
pub fn mnemo_home_dir() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(crate::policy::WORKSPACE_BRAIN_DIR))
}

/// Path to `~/.mnemo/workspaces.json`.
pub fn registry_path() -> Result<PathBuf, String> {
    Ok(mnemo_home_dir()?.join(WORKSPACES_FILE))
}

/// Verify neither `~/.mnemo` nor `~/.mnemo/workspaces.json` is a symbolic link.
pub fn check_registry_paths_no_symlink() -> Result<(PathBuf, PathBuf), String> {
    let dir = mnemo_home_dir()?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!(
                "{} is a symbolic link; refusing to read or write workspace bindings through a \
                 symlink",
                dir.display()
            ));
        }
        Ok(m) if !m.is_dir() => {
            return Err(format!(
                "{} exists and is not a directory; cannot access workspace bindings",
                dir.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("can't inspect {}: {e}", dir.display())),
    }
    let file = dir.join(WORKSPACES_FILE);
    match std::fs::symlink_metadata(&file) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!(
                "{} is a symbolic link; refusing to read or write workspace bindings through a \
                 symlink",
                file.display()
            ));
        }
        Ok(m) if !m.is_file() => {
            return Err(format!(
                "{} exists and is not a regular file",
                file.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("can't inspect {}: {e}", file.display())),
    }
    Ok((dir, file))
}

/// Read `~/.mnemo/workspaces.json` strictly read-only. Returns an empty registry
/// when the file does not exist or `$HOME` is unset. Refuses symlinks on
/// `~/.mnemo` and `~/.mnemo/workspaces.json`.
pub fn load_read_only() -> Result<WorkspaceRegistry, String> {
    if home_dir().is_err() {
        return Ok(WorkspaceRegistry::default());
    }
    let (_dir, file) = check_registry_paths_no_symlink()?;
    let raw = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorkspaceRegistry::default());
        }
        Err(e) => return Err(format!("can't read {}: {e}", file.display())),
    };
    let reg: WorkspaceRegistry =
        serde_json::from_str(&raw).map_err(|e| format!("can't parse {}: {e}", file.display()))?;
    if reg.version != REGISTRY_VERSION {
        return Err(format!(
            "{} has unsupported schema version {} (expected {})",
            file.display(),
            reg.version,
            REGISTRY_VERSION
        ));
    }
    Ok(reg)
}

/// Atomically persist `reg` to `~/.mnemo/workspaces.json` (`0600` inside
/// `0700` `~/.mnemo/`). Never writes inside any workspace directory.
pub fn save(reg: &WorkspaceRegistry) -> Result<(), String> {
    let (dir, dest) = check_registry_paths_no_symlink()?;
    if !dir.exists() {
        create_dir_0700(&dir)?;
    }
    let mut json = serde_json::to_string_pretty(reg)
        .map_err(|e| format!("can't serialize {}: {e}", dest.display()))?;
    json.push('\n');

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{WORKSPACES_FILE}.{}.{seq}.tmp",
        std::process::id()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("can't write {}: {e}", dest.display()));
    }
    Ok(())
}

impl WorkspaceRegistry {
    /// Look up the bound brain path for an exact workspace root `dir`.
    /// Blocks `$HOME` and `/` on read so a tampered registry entry can never
    /// hijack unrelated directories.
    pub fn lookup_for_root(&self, dir: &Path) -> Option<PathBuf> {
        if self.workspaces.is_empty() || crate::policy::is_home_or_root(dir) {
            return None;
        }
        let canon = canonicalize_allowing_missing(dir);
        let key = canon.to_string_lossy();
        if let Some(val) = self.workspaces.get(key.as_ref()) {
            return Some(PathBuf::from(val));
        }
        for (k, v) in &self.workspaces {
            let kp = Path::new(k);
            if crate::policy::is_home_or_root(kp) {
                continue;
            }
            if canonicalize_allowing_missing(kp) == canon {
                return Some(PathBuf::from(v));
            }
        }
        None
    }
}

/// Look up the bound brain path for exact workspace root `dir` from
/// `~/.mnemo/workspaces.json` (read-only), enforcing symlink refusal on
/// `~/.mnemo`, `workspaces.json`, and the bound brain path, and blocking
/// `$HOME` / `/`.
pub fn lookup_exact(dir: &Path) -> Result<Option<PathBuf>, String> {
    if crate::policy::is_home_or_root(dir) {
        return Ok(None);
    }
    let reg = load_read_only()?;
    let Some(brain) = reg.lookup_for_root(dir) else {
        return Ok(None);
    };
    crate::policy::check_brain_no_symlink(&brain)?;
    Ok(Some(brain))
}

/// Given a git common directory (which may be uncanonicalized, e.g. from
/// `common_dir_fast` ending in `../..`), canonicalize it and, when its final
/// component is `.git`, return its parent `<main_repo>` (when non-empty and
/// not `$HOME` or `/`).
pub fn git_main_checkout_from_common_dir(git_common_dir: &Path) -> Option<PathBuf> {
    let canon = canonicalize_allowing_missing(git_common_dir);
    if canon.file_name().and_then(|s| s.to_str()) != Some(".git") {
        return None;
    }
    let parent = canon.parent().filter(|p| !p.as_os_str().is_empty())?;
    if crate::policy::is_home_or_root(parent) {
        return None;
    }
    Some(parent.to_path_buf())
}

/// Look up a `workspaces.json` binding for a Git checkout `(toplevel,
/// git_common_dir)`, checking `toplevel` AND (for linked worktrees) the main
/// checkout derived from `git_common_dir`.
///
/// Fails loudly with a split-brain error if both `toplevel` and `<main_repo>`
/// bind distinct brains. Returns `Ok(Some((bound_workspace_root, brain_path)))`.
pub fn lookup_git_workspace_binding(
    toplevel: &Path,
    git_common_dir: &Path,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let tl_canon = canonicalize_allowing_missing(toplevel);
    let tl_bound = lookup_exact(&tl_canon)?;
    let main_repo = git_main_checkout_from_common_dir(git_common_dir)
        .filter(|m| canonicalize_allowing_missing(m) != tl_canon);
    let Some(main_root) = main_repo else {
        return Ok(tl_bound.map(|b| (tl_canon, b)));
    };
    let main_bound = lookup_exact(&main_root)?;
    match (tl_bound, main_bound) {
        (Some(a), Some(b)) => {
            if canonicalize_allowing_missing(&a) != canonicalize_allowing_missing(&b) {
                return Err(format!(
                    "split-brain conflict for linked Git worktree {}: worktree binds {} while \
                     main checkout {} binds {}; refusing to pick one silently. Run `mnemo \
                     workspaces unbind {}` or `mnemo workspaces unbind {}` to resolve",
                    tl_canon.display(),
                    a.display(),
                    main_root.display(),
                    b.display(),
                    tl_canon.display(),
                    main_root.display()
                ));
            }
            Ok(Some((tl_canon, a)))
        }
        (Some(a), None) => Ok(Some((tl_canon, a))),
        (None, Some(b)) => Ok(Some((main_root, b))),
        (None, None) => Ok(None),
    }
}

/// Reverse lookup: given a brain file path, return its bound `workspace_root`
/// from `~/.mnemo/workspaces.json` (blocking `$HOME` and `/` on read).
pub fn reverse_lookup(brain: &Path) -> Result<Option<PathBuf>, String> {
    let reg = load_read_only()?;
    if reg.workspaces.is_empty() {
        return Ok(None);
    }
    let target = canonicalize_allowing_missing(brain);
    for (k, v) in &reg.workspaces {
        let kp = Path::new(k);
        if crate::policy::is_home_or_root(kp) {
            continue;
        }
        if canonicalize_allowing_missing(Path::new(v)) == target {
            return Ok(Some(canonicalize_allowing_missing(kp)));
        }
    }
    Ok(None)
}

/// Fail loudly when a workspace root has BOTH an in-workspace brain
/// (`.git/mnemo/project.mnemo`, `.mnemo/project.mnemo`, or
/// `.mnemo.nosync/project.mnemo`) AND a distinct `~/.mnemo/workspaces.json`
/// binding.
pub fn check_dual_brain_conflict(
    ws_root: &Path,
    in_workspace_brain: Option<&Path>,
    bound_brain: Option<&Path>,
) -> Result<(), String> {
    let (Some(in_ws), Some(bound)) = (in_workspace_brain, bound_brain) else {
        return Ok(());
    };
    if canonicalize_allowing_missing(in_ws) == canonicalize_allowing_missing(bound) {
        return Ok(());
    }
    Err(format!(
        "split-brain conflict for workspace {}: found BOTH an in-workspace brain ({}) and a \
         ~/.mnemo/workspaces.json binding ({}); refusing to pick one silently. Run `mnemo \
         workspaces unbind` to use the in-workspace brain, or move/remove {} to keep the bound \
         brain",
        ws_root.display(),
        in_ws.display(),
        bound.display(),
        in_ws.display()
    ))
}

/// Classify `path` using [`crate::shared::classify_synced_for_user`].
pub fn classify_synced_path(path: &Path) -> Option<String> {
    crate::shared::classify_synced_for_user(path)
}

/// Refuse a brain path that falls inside a cloud-synced folder (iCloud Drive,
/// File Provider CloudStorage, or `~/Desktop` / `~/Documents` without
/// `*.nosync`).
pub fn validate_non_synced_brain_path(path: &Path) -> Result<(), String> {
    if let Some(msg) = classify_synced_path(path) {
        let detail = msg
            .strip_prefix("refuse: ")
            .or_else(|| msg.strip_prefix("warn: "))
            .unwrap_or(&msg);
        return Err(format!(
            "refusing cloud-synced brain path ({detail}); choose a local non-synced directory \
             such as ~/.mnemo/brains/ or ~/Brains/"
        ));
    }
    Ok(())
}

/// Record `canonical(workspace_root) -> canonical(brain_path)` atomically in
/// `~/.mnemo/workspaces.json`.
pub fn bind(workspace_root: &Path, brain_path: &Path) -> Result<(PathBuf, PathBuf), String> {
    if crate::policy::is_home_or_root(workspace_root) {
        return Err(format!(
            "refusing to bind {} (home directory or filesystem root) in ~/.mnemo/workspaces.json",
            workspace_root.display()
        ));
    }
    crate::policy::check_brain_no_symlink(brain_path)?;
    validate_non_synced_brain_path(brain_path)?;
    let ws_canon = canonicalize_allowing_missing(workspace_root);
    let brain_canon = canonicalize_allowing_missing(brain_path);
    if crate::policy::is_home_or_root(&ws_canon) {
        return Err(format!(
            "refusing to bind {} (home directory or filesystem root) in ~/.mnemo/workspaces.json",
            ws_canon.display()
        ));
    }
    let mut reg = load_read_only()?;
    let stale_keys: Vec<String> = reg
        .workspaces
        .keys()
        .filter(|k| canonicalize_allowing_missing(Path::new(k)) == ws_canon)
        .cloned()
        .collect();
    for k in stale_keys {
        reg.workspaces.remove(&k);
    }
    reg.workspaces.insert(
        ws_canon.to_string_lossy().into_owned(),
        brain_canon.to_string_lossy().into_owned(),
    );
    save(&reg)?;
    Ok((ws_canon, brain_canon))
}

/// Remove the workspace binding for `workspace_root` from
/// `~/.mnemo/workspaces.json` (never deletes the `.mnemo` file).
pub fn unbind(workspace_root: &Path) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let ws_canon = canonicalize_allowing_missing(workspace_root);
    let mut reg = load_read_only()?;
    let matched_key = reg
        .workspaces
        .keys()
        .find(|k| canonicalize_allowing_missing(Path::new(k)) == ws_canon)
        .cloned();
    let Some(key) = matched_key else {
        return Ok(None);
    };
    let brain = reg
        .workspaces
        .remove(&key)
        .map(PathBuf::from)
        .unwrap_or_default();
    save(&reg)?;
    Ok(Some((PathBuf::from(key), brain)))
}

/// Remove stale entries whose workspace directory or brain file no longer
/// exists on disk (never deletes any `.mnemo` files).
pub fn prune(dry_run: bool) -> Result<Vec<PrunedEntry>, String> {
    let mut reg = load_read_only()?;
    let mut removed = Vec::new();
    let keys: Vec<String> = reg.workspaces.keys().cloned().collect();
    for ws in keys {
        let Some(brain) = reg.workspaces.get(&ws).cloned() else {
            continue;
        };
        let ws_missing = !Path::new(&ws).is_dir();
        let brain_missing = !Path::new(&brain).is_file();
        if ws_missing || brain_missing {
            let reason = match (ws_missing, brain_missing) {
                (true, true) => "workspace and brain missing".to_string(),
                (true, false) => "workspace directory missing".to_string(),
                (false, true) => "brain file missing".to_string(),
                (false, false) => unreachable!(),
            };
            removed.push(PrunedEntry {
                workspace: ws.clone(),
                brain,
                reason,
            });
            if !dry_run {
                reg.workspaces.remove(&ws);
            }
        }
    }
    if !dry_run && !removed.is_empty() {
        save(&reg)?;
    }
    Ok(removed)
}

/// Create missing parent directories for `brain`, setting mode `0700` ONLY on
/// directories that `mnemo` itself creates — NEVER `chmod`ing an existing
/// user-owned parent directory (such as `~/Brains` or `$HOME`). Refuses
/// symlinks on `brain` and its existing parent directory.
pub fn create_brain_parent_dir(brain: &Path) -> Result<(), String> {
    if std::fs::symlink_metadata(brain).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "{} is a symbolic link; a bound brain must be a real file",
            brain.display()
        ));
    }
    let parent = brain
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("{}: no parent directory", brain.display()))?;
    match std::fs::symlink_metadata(parent) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!(
                "{} is a symbolic link; refusing to place a project brain inside a symlinked \
                 directory",
                parent.display()
            ));
        }
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(format!(
                "{} exists and is not a directory",
                parent.display()
            ))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("can't inspect {}: {e}", parent.display())),
    }

    // Walk up to find the nearest existing ancestor, then create each missing
    // segment with mode 0700 without touching any pre-existing directory.
    let mut to_create: Vec<PathBuf> = Vec::new();
    let mut cur = parent;
    loop {
        match std::fs::symlink_metadata(cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{} is a symbolic link; refusing to create a brain directory under a symlink",
                    cur.display()
                ));
            }
            Ok(m) if m.is_dir() => break,
            Ok(_) => return Err(format!("{} exists and is not a directory", cur.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                to_create.push(cur.to_path_buf());
                match cur.parent().filter(|p| !p.as_os_str().is_empty()) {
                    Some(p) => cur = p,
                    None => break,
                }
            }
            Err(e) => return Err(format!("can't inspect {}: {e}", cur.display())),
        }
    }
    for dir in to_create.into_iter().rev() {
        create_dir_0700(&dir)?;
    }
    Ok(())
}

fn create_dir_0700(dir: &Path) -> Result<(), String> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    match b.create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            match std::fs::symlink_metadata(dir) {
                Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
                _ => Err(format!(
                    "{} appeared while it was being created and is not a real directory",
                    dir.display()
                )),
            }
        }
        Err(e) => Err(format!("can't create {}: {e}", dir.display())),
    }
}

/// Compute the deterministic local default brain path for a cloud-synced
/// workspace: `<base_dir>/<slug>-<8-char-sha256-of-canonical-root>.mnemo`,
/// where `<base_dir>` is `$MNEMO_BRAIN_DIR` (if set & non-empty), else
/// `workspaces.json.default_brain_dir`, else `~/.mnemo/brains/`.
pub fn default_local_brain_path_for(workspace_root: &Path) -> Result<PathBuf, String> {
    let reg = load_read_only()?;
    let base_dir = if let Some(raw) = std::env::var_os(BRAIN_DIR_ENV).filter(|v| !v.is_empty()) {
        expand_tilde(Path::new(&raw))?
    } else if let Some(ref cfg_dir) = reg.default_brain_dir {
        if cfg_dir.trim().is_empty() {
            mnemo_home_dir()?.join(BRAINS_SUBDIR)
        } else {
            expand_tilde(Path::new(cfg_dir.trim()))?
        }
    } else {
        mnemo_home_dir()?.join(BRAINS_SUBDIR)
    };
    if std::fs::symlink_metadata(&base_dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "{} is a symbolic link; default brain directory must be a real directory",
            base_dir.display()
        ));
    }
    validate_non_synced_brain_path(&base_dir)?;

    let canon_root = canonicalize_allowing_missing(workspace_root);
    let slug = workspace_slug(&canon_root);
    let digest = Sha256::digest(canon_root.to_string_lossy().as_bytes());
    let hash8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    Ok(base_dir.join(format!("{slug}-{hash8}.mnemo")))
}

fn workspace_slug(root: &Path) -> String {
    let raw = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace");
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "workspace".to_string()
    } else {
        trimmed
    }
}

/// Ephemeral sidecar directory path (`<brain>.mnemo-shared`) for a brain file.
pub fn sidecar_dir_for(brain: &Path) -> PathBuf {
    crate::shared::sidecar_path(brain)
}

/// Inspect every entry in `~/.mnemo/workspaces.json` for `mnemo workspaces list`
/// and `mnemo doctor`.
pub fn inspect_entries() -> Result<Vec<WorkspaceEntryStatus>, String> {
    let reg = load_read_only()?;
    let mut out = Vec::with_capacity(reg.workspaces.len());
    for (ws, brain) in reg.workspaces {
        let ws_path = Path::new(&ws);
        let brain_path = Path::new(&brain);
        let state = if crate::policy::is_home_or_root(ws_path) {
            WorkspaceBindingState::BlockedHomeOrRoot
        } else if let Err(reason) = crate::policy::check_brain_no_symlink(brain_path) {
            WorkspaceBindingState::Symlink { reason }
        } else {
            let missing_workspace = !ws_path.is_dir();
            let missing_brain = !brain_path.is_file();
            if missing_workspace || missing_brain {
                WorkspaceBindingState::Stale {
                    missing_workspace,
                    missing_brain,
                }
            } else if let Some(in_ws) = find_any_in_workspace_brain(ws_path) {
                if canonicalize_allowing_missing(&in_ws)
                    != canonicalize_allowing_missing(brain_path)
                {
                    WorkspaceBindingState::DualBrainConflict {
                        in_workspace_brain: in_ws.display().to_string(),
                    }
                } else {
                    WorkspaceBindingState::Ok
                }
            } else {
                WorkspaceBindingState::Ok
            }
        };
        out.push(WorkspaceEntryStatus {
            workspace: ws,
            brain,
            state,
        });
    }
    Ok(out)
}

/// Best-effort check for an existing in-workspace brain at `ws_root` (`.git/mnemo/project.mnemo`,
/// `.mnemo/project.mnemo`, or `.mnemo.nosync/project.mnemo`), used by `workspaces list` / `doctor`.
fn find_any_in_workspace_brain(ws_root: &Path) -> Option<PathBuf> {
    // Check `.git` directory or gitdir worktree pointer without spawning git.
    let dot_git = ws_root.join(".git");
    if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
        let common = if meta.is_dir() {
            Some(dot_git)
        } else if meta.is_file() {
            std::fs::read_to_string(&dot_git)
                .ok()
                .and_then(|t| t.trim_end().strip_prefix("gitdir: ").map(str::to_string))
                .map(|raw| {
                    let gd = ws_root.join(raw);
                    match std::fs::read_to_string(gd.join("commondir")) {
                        Ok(c) => gd.join(c.trim_end()),
                        Err(_) => gd,
                    }
                })
        } else {
            None
        };
        if let Some(c) = common {
            let gb = c.join("mnemo").join(crate::policy::WORKSPACE_BRAIN_FILE);
            if gb.is_file() {
                return Some(gb);
            }
        }
    }
    for dir_name in [
        crate::policy::WORKSPACE_BRAIN_DIR,
        crate::policy::WORKSPACE_BRAIN_DIR_NOSYNC,
    ] {
        let p = ws_root
            .join(dir_name)
            .join(crate::policy::WORKSPACE_BRAIN_FILE);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}
