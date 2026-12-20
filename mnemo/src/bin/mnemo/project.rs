//! 12.2 step 1: the project brain, found without a path
//! (`docs/design/12.2-onboard.md`, section 3).
//!
//! A project's brain is `<git-common-dir>/mnemo/project.mnemo`. The common
//! dir is the same from every worktree of a repository, git never tracks
//! it, and the brain's shared-mode sidecar stays inside it too. Commands
//! whose brain argument may be left out find it from where they start:
//! `-C <dir>` when given (the process has already moved there), else
//! `CLAUDE_PROJECT_DIR` when Claude Code set it (absolute), else the working
//! directory.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The brain's directory inside the git common dir.
pub const DIR: &str = "mnemo";
/// The brain's directory inside a non-git workspace root (`REV-048.1`).
pub const WORKSPACE_DIR: &str = mnemo_engine::WORKSPACE_BRAIN_DIR;
/// The brain's file name.
pub const FILE: &str = mnemo_engine::WORKSPACE_BRAIN_FILE;
/// Environment variable overriding the default `~/.mnemo/personal.mnemo` path.
pub const PERSONAL_ENV: &str = "MNEMO_PERSONAL_BRAIN";
/// Default personal brain directory under the user's home directory.
pub const PERSONAL_DIR: &str = ".mnemo";
/// Default personal brain file name.
pub const PERSONAL_FILE: &str = "personal.mnemo";

/// Resolve the user's personal brain path (`$MNEMO_PERSONAL_BRAIN` if set and
/// non-empty, else `~/.mnemo/personal.mnemo`). Returns `(path, is_default)`.
pub fn personal_path() -> Result<(PathBuf, bool), String> {
    if let Some(raw) = std::env::var_os(PERSONAL_ENV).filter(|v| !v.is_empty()) {
        let s = raw.to_string_lossy();
        let expanded = if s == "~" {
            home_dir()?
        } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
            home_dir()?.join(rest)
        } else {
            PathBuf::from(raw)
        };
        return Ok((expanded, false));
    }
    Ok((home_dir()?.join(PERSONAL_DIR).join(PERSONAL_FILE), true))
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "can't find the home directory (HOME isn't set)".to_string())
}

/// Create the personal brain's parent directory (mode 0700 on Unix).
///
/// When `is_default` is `true` (auto-discovered `~/.mnemo/personal.mnemo`),
/// `refuse_link` and `create_dir`'s symlink check are strictly enforced
/// (`RB-011.2`). When `is_default` is `false` (explicit `MNEMO_PERSONAL_BRAIN`
/// override, e.g. under `/tmp` which symlinks to `/private/tmp` on macOS),
/// parent directories are created without rejecting symlinked ancestors
/// (`fact.personal-brain-env-symlink`).
pub fn create_personal_dir(brain: &Path, is_default: bool) -> Result<(), String> {
    if is_default {
        refuse_link(brain)?;
        let dir = brain
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| format!("{}: no parent directory", brain.display()))?;
        if let Some(grandparent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !grandparent.exists() {
                std::fs::create_dir_all(grandparent)
                    .map_err(|e| format!("can't create {}: {e}", grandparent.display()))?;
            }
        }
        return create_dir(brain);
    }
    let dir = brain
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("{}: no parent directory", brain.display()))?;
    if dir.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Where the lookup starts: the working directory when `-C` moved the
/// process there, else `CLAUDE_PROJECT_DIR` when it's set and absolute,
/// else the working directory. The flag says it was `CLAUDE_PROJECT_DIR`.
pub fn start_dir(moved: bool) -> Result<(PathBuf, bool), String> {
    if !moved {
        if let Some(d) = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from) {
            if d.is_absolute() {
                return Ok((d, true));
            }
        }
    }
    std::env::current_dir()
        .map(|d| (d, false))
        .map_err(|e| format!("can't read the working directory: {e}"))
}

/// Resolve `(workspace_root, brain_path, git_common_dir)` starting at `start`
/// (`REV-048.1`):
/// - Priority 1 (Git repo): `<git-common-dir>/mnemo/project.mnemo`
/// - Priority 1b (Migrated repo safety): if in a git repo and Priority 1 does
///   not exist yet, adopt `<git-toplevel>/.mnemo/project.mnemo` (refusing symlinks)
/// - Priority 2 (Non-git folder): walk up ancestors for `.mnemo/project.mnemo`
///   stopping strictly before `$HOME` and `/` (refusing symlinks)
/// - If `creating` is true and no existing brain was found outside git, return
///   `<start>/.mnemo/project.mnemo` unless `start` is `$HOME` or `/`.
pub fn resolve_brain_at(
    start: &Path,
    creating: bool,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
    if let Ok(common) = common_dir(start) {
        let tl = toplevel(start).ok();
        let git_brain = common.join(DIR).join(FILE);
        refuse_link(&git_brain)?;
        if git_brain.is_file() {
            return Ok((
                tl.unwrap_or_else(|| common.clone()),
                git_brain,
                Some(common),
            ));
        }
        if let Some(ref root) = tl {
            if let Some(migrated) = mnemo_engine::find_migrated_git_workspace_brain(root)? {
                return Ok((root.clone(), migrated, Some(common)));
            }
        }
        return Ok((
            tl.unwrap_or_else(|| common.clone()),
            git_brain,
            Some(common),
        ));
    }
    if let Some((ws_root, brain)) = mnemo_engine::find_non_git_workspace_brain(start)? {
        return Ok((ws_root, brain, None));
    }
    if creating {
        if mnemo_engine::is_home_or_root(start) {
            return Err(format!(
                "refusing to create a project brain at {} (home directory or filesystem root); \
                 run this inside a project folder, or use `mnemo init --personal` for \
                 ~/.mnemo/personal.mnemo",
                start.display()
            ));
        }
        let ws_root = std::fs::canonicalize(start)
            .map(plain)
            .unwrap_or_else(|_| start.to_path_buf());
        let brain = ws_root.join(WORKSPACE_DIR).join(FILE);
        refuse_link(&brain)?;
        return Ok((ws_root, brain, None));
    }
    Err(format!(
        "no project brain here: {} isn't in a git repository and has no .mnemo/project.mnemo in \
         its ancestors; run `mnemo init` or `mnemo onboard` here, or give the brain's path",
        start.display()
    ))
}

/// The project brain from where the lookup starts (`creating = true` allows
/// pathless `mnemo init` in a non-git folder, creating `<cwd>/.mnemo/project.mnemo`
/// while refusing `$HOME` and `/`). When lookup started from
/// `CLAUDE_PROJECT_DIR` and the working directory resolves to a different
/// project brain, one line on stderr says which brain is used
/// (12.2 step 1's review: an agent that `cd`s to another repository in a
/// Claude Code session would otherwise get the session's brain silently).
/// `quiet` skips the line, for a hook, whose stderr isn't the user's.
pub fn find_with_mode(moved: bool, quiet: bool, creating: bool) -> Result<PathBuf, String> {
    let (start, from_env) = start_dir(moved)?;
    let (_root, brain, _common) = resolve_brain_at(&start, creating)?;
    if from_env && !quiet {
        if let Ok(cwd) = std::env::current_dir() {
            let here = std::fs::canonicalize(&cwd).unwrap_or(cwd);
            let there = std::fs::canonicalize(&start).unwrap_or_else(|_| start.clone());
            // The second lookup runs only when the two differ (a
            // subdirectory may be another workspace, so it isn't skipped).
            if here != there {
                if let Ok((_, other_brain, _)) = resolve_brain_at(&here, false) {
                    if other_brain != brain {
                        eprintln!(
                            "mnemo: using the project brain of $CLAUDE_PROJECT_DIR ({}); \
                             -C . uses this directory's",
                            brain.display()
                        );
                    }
                }
            }
        }
    }
    Ok(brain)
}

/// Fast in-process workspace root (`REV-048.1`): git work-tree root via
/// [`toplevel_fast`], else nearest ancestor containing `.mnemo/project.mnemo`
/// (stopping strictly before `$HOME` and `/`).
pub fn workspace_root_fast(start: &Path) -> Option<PathBuf> {
    toplevel_fast(start).or_else(|| {
        mnemo_engine::find_non_git_workspace_brain(start)
            .ok()
            .flatten()
            .map(|(root, _)| root)
    })
}

/// Workspace root from `start` (`REV-048.1`): git work-tree root via
/// [`toplevel`], else nearest ancestor containing `.mnemo/project.mnemo`
/// (stopping strictly before `$HOME` and `/`), else `start`.
pub fn workspace_root(start: &Path) -> PathBuf {
    toplevel(start)
        .ok()
        .or_else(|| {
            mnemo_engine::find_non_git_workspace_brain(start)
                .ok()
                .flatten()
                .map(|(root, _)| root)
        })
        .unwrap_or_else(|| start.to_path_buf())
}

/// RB-011.2: a project brain found without a path must be a real file in a
/// real directory. A symbolic link in either place (one a cloned or
/// unpacked repository can carry) could lead to another project's brain, so
/// it's refused; a brain named by its path may still be a link.
pub fn refuse_link(brain: &Path) -> Result<(), String> {
    mnemo_engine::check_brain_no_symlink(brain)
}

/// The git common dir of the repository `start` is in, absolute.
/// 13a (R-010.6): the git common directory found without running git, for
/// the per-turn hook, which runs on every turn: the nearest `.git` above
/// `start` that's a directory (a repository), or a `gitdir: ` file (a
/// worktree or a submodule), following a worktree's `commondir`. `None`
/// for anything else (a `GIT_DIR` or `GIT_COMMON_DIR` in the environment,
/// a `.git` it can't read): then [`common_dir`] asks git.
pub fn common_dir_fast(start: &Path) -> Option<PathBuf> {
    // RB-012.6 item 1: anything that changes how git discovers a
    // repository goes to git.
    for v in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    ] {
        if std::env::var_os(v).is_some() {
            return None;
        }
    }
    let mut d = Some(start);
    while let Some(dir) = d {
        // A directory that looks like a bare repository: git would stop
        // here, so let it answer.
        if dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
            return None;
        }
        let dot = dir.join(".git");
        match std::fs::symlink_metadata(&dot) {
            Ok(m) if m.is_dir() => return Some(dot),
            Ok(m) if m.is_file() => {
                let text = std::fs::read_to_string(&dot).ok()?;
                let gitdir = text.trim_end().strip_prefix("gitdir: ")?;
                let gitdir = dir.join(gitdir);
                return match std::fs::read_to_string(gitdir.join("commondir")) {
                    Ok(c) => Some(gitdir.join(c.trim_end())),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(gitdir),
                    Err(_) => None,
                };
            }
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => d = dir.parent(),
            Err(_) => return None,
        }
    }
    None
}

pub fn common_dir(start: &Path) -> Result<PathBuf, String> {
    let out = Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(start)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "no project brain here: finding it needs git, which isn't on the PATH; \
                     give the brain's path ({e})"
                )
            } else {
                format!(
                    "no project brain here: git didn't run in {}: {e}",
                    start.display()
                )
            }
        })?;
    if !out.status.success() {
        return Err(format!(
            "no project brain here: {} isn't in a git repository; run this in one, or give \
             the brain's path",
            start.display()
        ));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| "no project brain here: git printed a path that isn't UTF-8".to_string())?;
    let line = text.trim_end_matches(['\n', '\r']);
    if line.is_empty() {
        return Err("no project brain here: git printed no common dir".into());
    }
    // Older git prints it relative to where it ran (`.git`, `../../.git`).
    let dir = start.join(line);
    std::fs::canonicalize(&dir)
        .map(plain)
        .map_err(|e| format!("no project brain here: {}: {e}", dir.display()))
}

/// `p` without Windows' verbatim prefix (`\\?\C:\…` from `canonicalize`),
/// which a client may not run a command from, and a person doesn't expect
/// to read. A path the prefix is needed for (over 260 characters) keeps it.
pub fn plain(p: PathBuf) -> PathBuf {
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

/// Create the brain's directory, mode 0700 on Unix, if it isn't there. A
/// symlink in its place is refused, so the brain can't be steered out of
/// the repository.
pub fn create_dir(brain: &Path) -> Result<(), String> {
    let dir = brain
        .parent()
        .ok_or_else(|| format!("{}: no parent directory", brain.display()))?;
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!(
                "{} is a symbolic link; the project brain's directory must be a real one",
                dir.display()
            ))
        }
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => return Err(format!("{} exists and isn't a directory", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    // Only Unix sets a mode, so elsewhere `b` is never changed.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    match b.create(dir) {
        Ok(()) => Ok(()),
        // Made by another process since the check: check it again.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            match std::fs::symlink_metadata(dir) {
                Ok(m) if m.is_dir() => Ok(()),
                _ => Err(format!(
                    "{} appeared while it was being created, and isn't a directory",
                    dir.display()
                )),
            }
        }
        Err(e) => Err(format!("can't create {}: {e}", dir.display())),
    }
}

/// The marked block `onboard` keeps in `<git-common-dir>/info/exclude`: the
/// files it wrote for this user inside the work tree, so git doesn't offer
/// to commit them. `onboard --undo` removes the block.
pub const EXCLUDE_OPEN: &str =
    "# >>> mnemo onboard: files it wrote for this user (mnemo onboard --undo removes this block)";
pub const EXCLUDE_CLOSE: &str = "# <<< mnemo onboard";

/// The exclude file's path.
pub fn exclude_path(common: &Path) -> PathBuf {
    common.join("info").join("exclude")
}

/// `text` (the exclude file's) with `lines` in the marked block, added once;
/// the rest of the file as it was. `lines` empty removes the block.
pub fn with_excluded(text: &str, lines: &[String]) -> String {
    let mut before = Vec::new();
    let mut after = Vec::new();
    let mut inside: Vec<String> = Vec::new();
    let mut state = 0; // 0 before, 1 inside, 2 after
    for l in text.lines() {
        match state {
            0 if l == EXCLUDE_OPEN => state = 1,
            1 if l == EXCLUDE_CLOSE => state = 2,
            // A block whose closing line was edited away ends at the first
            // line that isn't one of ours (RB-011.5 item 5).
            1 if !l.starts_with('/') => {
                state = 2;
                after.push(l.to_string());
            }
            0 => before.push(l.to_string()),
            1 => inside.push(l.to_string()),
            _ => after.push(l.to_string()),
        }
    }
    let mut keep: Vec<String> = Vec::new();
    if !lines.is_empty() {
        for l in inside.iter().chain(lines) {
            if !keep.contains(l) {
                keep.push(l.clone());
            }
        }
    }
    let mut out: Vec<String> = before;
    if !keep.is_empty() {
        out.push(EXCLUDE_OPEN.to_string());
        out.extend(keep);
        out.push(EXCLUDE_CLOSE.to_string());
    }
    out.extend(after);
    let mut s = out.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// A work-tree file as an exclude pattern: `/` and its path from the root.
pub fn exclude_line(root: &Path, file: &Path) -> Option<String> {
    let rel = file.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(format!("/{}", parts.join("/")))
}

/// In-process work-tree root discovery (`RB-026.4`): walks parent directories
/// looking for `.git` (dir or worktree file) with zero git subprocesses when no
/// `GIT_*` discovery env overrides are set. Returns `None` for bare repos or
/// custom git env setups so callers can fall back to [`toplevel`].
pub fn toplevel_fast(start: &Path) -> Option<PathBuf> {
    for v in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    ] {
        if std::env::var_os(v).is_some() {
            return None;
        }
    }
    let mut d = Some(start);
    while let Some(dir) = d {
        if dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir() {
            return None;
        }
        let dot = dir.join(".git");
        match std::fs::symlink_metadata(&dot) {
            Ok(m) if m.is_dir() || m.is_file() => {
                return Some(
                    std::fs::canonicalize(dir)
                        .map(plain)
                        .unwrap_or_else(|_| dir.to_path_buf()),
                );
            }
            Ok(_) => return None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => d = dir.parent(),
            Err(_) => return None,
        }
    }
    None
}

/// In-process `.git/HEAD` SHA resolver (`RB-026.4`): resolves the current HEAD
/// commit SHA without spawning `git`, handling normal repos, linked worktrees,
/// detached HEADs, loose refs, and `packed-refs`. Returns `None` if unresolved
/// so callers can fall back to `git show`.
pub fn head_sha_fast(repo_root: &Path) -> Option<String> {
    for v in ["GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE"] {
        if std::env::var_os(v).is_some() {
            return None;
        }
    }
    let dot = repo_root.join(".git");
    let meta = std::fs::symlink_metadata(&dot).ok()?;
    let (gitdir, commondir) = if meta.is_dir() {
        (dot.clone(), dot)
    } else if meta.is_file() {
        let text = std::fs::read_to_string(&dot).ok()?;
        let raw = text.trim_end().strip_prefix("gitdir: ")?;
        let gd = repo_root.join(raw);
        let cd = match std::fs::read_to_string(gd.join("commondir")) {
            Ok(c) => gd.join(c.trim_end()),
            Err(_) => gd.clone(),
        };
        (gd, cd)
    } else {
        return None;
    };
    let head_raw = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head_raw.trim();
    if let Some(refname) = head.strip_prefix("ref: ") {
        let refname = refname.trim();
        for base in [&gitdir, &commondir] {
            if let Ok(s) = std::fs::read_to_string(base.join(refname)) {
                let sha = s.trim();
                if (sha.len() == 40 || sha.len() == 64)
                    && sha.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Some(sha.to_string());
                }
            }
        }
        if let Ok(packed) = std::fs::read_to_string(commondir.join("packed-refs")) {
            for line in packed.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') || l.starts_with('^') {
                    continue;
                }
                if let Some((sha, name)) = l.split_once(' ') {
                    if name.trim() == refname
                        && (sha.len() == 40 || sha.len() == 64)
                        && sha.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        return Some(sha.to_string());
                    }
                }
            }
        }
        None
    } else if (head.len() == 40 || head.len() == 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
    {
        Some(head.to_string())
    } else {
        None
    }
}

/// The work tree's root from `start` (`git rev-parse --show-toplevel`).
pub fn toplevel(start: &Path) -> Result<PathBuf, String> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("git didn't run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{} isn't in a git work tree; run this in one",
            start.display()
        ));
    }
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim().to_string());
    std::fs::canonicalize(&p)
        .map(plain)
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// Whether git tracks `file` (then an exclude line has no effect).
pub fn tracked(root: &Path, file: &Path) -> bool {
    Command::new("git")
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(file)
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_drops_the_verbatim_prefix() {
        assert_eq!(
            plain(PathBuf::from(r"\\?\C:\x\mnemo.exe")),
            PathBuf::from(r"C:\x\mnemo.exe")
        );
        assert_eq!(
            plain(PathBuf::from(r"\\?\UNC\srv\share\a")),
            PathBuf::from(r"\\srv\share\a")
        );
        assert_eq!(
            plain(PathBuf::from("/usr/bin/mnemo")),
            PathBuf::from("/usr/bin/mnemo")
        );
    }

    #[test]
    fn the_exclude_block_is_added_once_and_removed_whole() {
        let base = "# git's own\n*.log\n";
        let a = with_excluded(base, &["/.cursor/mcp.json".into()]);
        assert!(a.starts_with(base), "{a}");
        assert_eq!(a.matches(EXCLUDE_OPEN).count(), 1);
        let b = with_excluded(&a, &["/.cursor/mcp.json".into(), "/.mcp.json".into()]);
        assert_eq!(b.matches("/.cursor/mcp.json").count(), 1, "{b}");
        assert!(b.contains("/.mcp.json"));
        assert_eq!(with_excluded(&b, &[]), base);
        assert_eq!(with_excluded("", &[]), "");
        // No closing line: the block ends at the first line not ours.
        let open = format!("{base}{EXCLUDE_OPEN}\n/.mcp.json\n\n# mine\n*.tmp\n");
        assert_eq!(
            with_excluded(&open, &[]),
            format!("{base}\n# mine\n*.tmp\n")
        );
    }
}
