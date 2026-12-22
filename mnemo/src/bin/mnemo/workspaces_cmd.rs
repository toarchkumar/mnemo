//! CLI commands for machine-local workspace bindings (`mnemo workspaces ...`),
//! relocating a workspace brain (`mnemo brain move <DEST>`), and read-only
//! workspace registry diagnostics (`mnemo doctor`).

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use mnemo_engine::workspaces::{self, WorkspaceBindingState};
use mnemo_engine::{DoctorCheck, DoctorStatus};

use super::project;

pub fn cmd_workspaces_list(json_out: bool) -> Result<(), String> {
    let entries = workspaces::inspect_entries()?;
    if json_out {
        let s = serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into());
        println!("{s}");
        return Ok(());
    }
    if entries.is_empty() {
        println!("no workspace bindings in ~/.mnemo/workspaces.json");
        return Ok(());
    }
    for e in &entries {
        let tag = match &e.state {
            WorkspaceBindingState::Ok => "[ok]".to_string(),
            WorkspaceBindingState::Stale {
                missing_workspace: true,
                missing_brain: true,
            } => "[stale: workspace and brain missing]".to_string(),
            WorkspaceBindingState::Stale {
                missing_workspace: true,
                missing_brain: false,
            } => "[stale: workspace missing]".to_string(),
            WorkspaceBindingState::Stale {
                missing_workspace: false,
                missing_brain: true,
            } => "[stale: brain missing]".to_string(),
            WorkspaceBindingState::Stale {
                missing_workspace: false,
                missing_brain: false,
            } => "[stale]".to_string(),
            WorkspaceBindingState::BlockedHomeOrRoot => "[invalid: home/root blocked]".to_string(),
            WorkspaceBindingState::Symlink { reason } => format!("[symlink: {reason}]"),
            WorkspaceBindingState::DualBrainConflict { in_workspace_brain } => {
                format!("[conflict: in-workspace brain also exists at {in_workspace_brain}]")
            }
        };
        println!("{} -> {}  {}", e.workspace, e.brain, tag);
    }
    Ok(())
}

/// Resolve the bound workspace root for pathless `mnemo workspaces unbind`:
/// checks git toplevel / main checkout first, then walks canonical ancestors
/// of `start` (stopping strictly before `$HOME` and `/`) directly against
/// `~/.mnemo/workspaces.json` so split-brain or broken-symlink bindings can
/// always be unbound even from nested subdirectories (`RB-033.3`).
fn resolve_unbind_target_from_start(start: &Path) -> Result<PathBuf, String> {
    let reg = workspaces::load_read_only()?;
    if let Ok(tl) = project::toplevel(start) {
        if reg.lookup_for_root(&tl).is_some() {
            return Ok(tl);
        }
        if let Ok(common) = project::common_dir(&tl) {
            if let Some(main_repo) = workspaces::git_main_checkout_from_common_dir(&common) {
                if reg.lookup_for_root(&main_repo).is_some() {
                    return Ok(main_repo);
                }
            }
        }
    }
    let start_canon = workspaces::canonicalize_allowing_missing(start);
    let home_canon = workspaces::home_dir()
        .ok()
        .map(|h| workspaces::canonicalize_allowing_missing(&h));
    let mut cur = Some(start_canon.as_path());
    while let Some(dir) = cur {
        if dir.parent().is_none() || home_canon.as_deref() == Some(dir) {
            break;
        }
        if reg.lookup_for_root(dir).is_some() {
            return Ok(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    Ok(project::workspace_root(start))
}

pub fn cmd_workspaces_unbind(workspace: Option<PathBuf>, moved: bool) -> Result<(), String> {
    let target = match workspace {
        Some(p) => {
            let expanded = workspaces::expand_tilde(&p)?;
            if expanded.is_absolute() {
                expanded
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("can't read working directory: {e}"))?
                    .join(expanded)
            }
        }
        None => {
            let (start, _) = project::start_dir(moved)?;
            resolve_unbind_target_from_start(&start)?
        }
    };
    match workspaces::unbind(&target)? {
        Some((ws, brain)) => {
            println!("unbound: {} -> {}", ws.display(), brain.display());
            println!(
                "kept: {} (unbind never deletes a brain file)",
                brain.display()
            );
            Ok(())
        }
        None => Err(format!(
            "no binding for {} in ~/.mnemo/workspaces.json",
            workspaces::canonicalize_allowing_missing(&target).display()
        )),
    }
}

pub fn cmd_workspaces_prune(dry_run: bool) -> Result<(), String> {
    let pruned = workspaces::prune(dry_run)?;
    if pruned.is_empty() {
        println!("nothing to prune in ~/.mnemo/workspaces.json");
        return Ok(());
    }
    let verb = if dry_run { "would prune" } else { "pruned" };
    for p in &pruned {
        println!("{verb}: {} -> {} ({})", p.workspace, p.brain, p.reason);
    }
    if !dry_run {
        println!(
            "removed {} stale binding(s) from ~/.mnemo/workspaces.json (no .mnemo files were deleted)",
            pruned.len()
        );
    }
    Ok(())
}

/// Move a file, falling back to copy + fsync + atomic rename + remove on
/// cross-device rename errors.
fn move_file_safely(src: &Path, dest: &Path) -> Result<(), String> {
    match std::fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            let parent = dest
                .parent()
                .ok_or_else(|| format!("{}: no parent directory", dest.display()))?;
            let tmp = parent.join(format!(".mnemo-move.{}.tmp", std::process::id()));
            let copy_res = (|| -> std::io::Result<()> {
                let mut reader = std::fs::File::open(src)?;
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut writer = opts.open(&tmp)?;
                std::io::copy(&mut reader, &mut writer)?;
                writer.sync_all()?;
                drop(writer);
                std::fs::rename(&tmp, dest)?;
                std::fs::remove_file(src)?;
                Ok(())
            })();
            if let Err(copy_err) = copy_res {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!(
                    "can't move {} -> {} (rename failed: {rename_err}; copy fallback failed: {copy_err})",
                    src.display(),
                    dest.display()
                ));
            }
            Ok(())
        }
    }
}

fn is_default_in_workspace_location(
    ws_root: &Path,
    common: Option<&Path>,
    dest_canon: &Path,
) -> bool {
    let mut defaults = vec![
        ws_root.join(project::WORKSPACE_DIR).join(project::FILE),
        ws_root
            .join(project::WORKSPACE_DIR_NOSYNC)
            .join(project::FILE),
    ];
    if let Some(c) = common {
        defaults.push(c.join(project::DIR).join(project::FILE));
    }
    defaults
        .iter()
        .any(|d| workspaces::canonicalize_allowing_missing(d) == dest_canon)
}

pub fn cmd_brain_move(dest_raw: PathBuf, moved: bool) -> Result<(), String> {
    let (start, _) = project::start_dir(moved)?;
    let (ws_root, src_brain, common) = project::resolve_brain_at(&start, false)?;
    if mnemo_engine::is_home_or_root(&ws_root) {
        return Err(format!(
            "refusing to bind {} (home directory or filesystem root)",
            ws_root.display()
        ));
    }
    project::refuse_link(&src_brain)?;
    if !src_brain.is_file() {
        return Err(format!(
            "no project brain file found at {} to move",
            src_brain.display()
        ));
    }

    let expanded = workspaces::expand_tilde(&dest_raw)?;
    let dest = if expanded.is_absolute() {
        expanded
    } else {
        std::env::current_dir()
            .map_err(|e| format!("can't read working directory: {e}"))?
            .join(expanded)
    };
    project::refuse_link(&dest)?;
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(format!(
            "destination {} already exists; refusing to overwrite it",
            dest.display()
        ));
    }
    workspaces::validate_non_synced_brain_path(&dest)?;

    let src_canon = workspaces::canonicalize_allowing_missing(&src_brain);
    let dest_canon = workspaces::canonicalize_allowing_missing(&dest);
    if src_canon == dest_canon {
        return Err(format!(
            "source and destination refer to the same file ({})",
            src_canon.display()
        ));
    }

    // Pre-validate ~/.mnemo/workspaces.json before moving the brain file so
    // symlink/parse issues fail before any filesystem mutation (`RB-033.3`).
    let pre_reg = workspaces::load_read_only()?;

    // Determine which workspace key should be bound/unbound in workspaces.json:
    // when moving a Git repo's shared `<common>/mnemo/project.mnemo` (or a brain
    // inherited from `<main_repo>`) from a linked worktree without a worktree-
    // specific binding, update `<main_repo>` so all worktrees stay synced (`RB-033.1`).
    let ws_canon = workspaces::canonicalize_allowing_missing(&ws_root);
    let bind_root = if let Some(ref c) = common {
        let shared_git_brain =
            workspaces::canonicalize_allowing_missing(&c.join(project::DIR).join(project::FILE));
        let main_repo = workspaces::git_main_checkout_from_common_dir(c);
        let has_wt_binding = pre_reg.lookup_for_root(&ws_canon).is_some();
        if !has_wt_binding {
            if let Some(main_root) = main_repo {
                if src_canon == shared_git_brain || pre_reg.lookup_for_root(&main_root).is_some() {
                    main_root
                } else {
                    ws_canon.clone()
                }
            } else {
                ws_canon.clone()
            }
        } else {
            ws_canon.clone()
        }
    } else {
        ws_canon.clone()
    };

    // Verify no active process holds the main brain lock or sidecar locks.
    let guard = mnemo_engine::try_acquire_move_lock(&src_canon)?;
    workspaces::create_brain_parent_dir(&dest)?;

    // On Windows an open handle blocks `rename`/`remove_file`; on Unix hold
    // the exclusive flock across the rename so no concurrent opener races in.
    #[cfg(windows)]
    drop(guard);

    move_file_safely(&src_canon, &dest)?;

    #[cfg(not(windows))]
    drop(guard);

    let final_dest = workspaces::canonicalize_allowing_missing(&dest);
    let moved_back_to_default =
        is_default_in_workspace_location(&bind_root, common.as_deref(), &final_dest);

    // Persist ~/.mnemo/workspaces.json BEFORE removing old sidecar / empty parent
    // dir, rolling back the file move cleanly if registry persistence fails (`RB-033.3`).
    let registry_result: Result<Option<(PathBuf, PathBuf)>, String> = if moved_back_to_default {
        workspaces::unbind(&bind_root).map(|_| None)
    } else {
        workspaces::bind(&bind_root, &final_dest).map(Some)
    };
    let bound_pair = match registry_result {
        Ok(pair) => pair,
        Err(reg_err) => {
            if let Err(rb_err) = move_file_safely(&final_dest, &src_canon) {
                return Err(format!(
                    "failed to update ~/.mnemo/workspaces.json ({reg_err}) and rollback failed \
                     ({rb_err}); your brain file is at {}",
                    final_dest.display()
                ));
            }
            return Err(format!(
                "failed to update ~/.mnemo/workspaces.json ({reg_err}); rolled back brain move \
                 to {}",
                src_canon.display()
            ));
        }
    };

    // Clean up old ephemeral `<old>.mnemo-shared/` sidecar directory.
    let old_sidecar = workspaces::sidecar_dir_for(&src_canon);
    if let Ok(meta) = std::fs::symlink_metadata(&old_sidecar) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            let _ = std::fs::remove_dir_all(&old_sidecar);
        }
    }
    // Remove now-empty `.mnemo` or `.mnemo.nosync` directory inside the workspace.
    if let Some(old_parent) = src_canon.parent() {
        let name = old_parent.file_name().and_then(|s| s.to_str());
        if matches!(
            name,
            Some(project::WORKSPACE_DIR) | Some(project::WORKSPACE_DIR_NOSYNC)
        ) && old_parent
            .parent()
            .map(workspaces::canonicalize_allowing_missing)
            == Some(ws_canon.clone())
        {
            let _ = std::fs::remove_dir(old_parent);
        }
    }

    if let Some((ws_bound, brain_bound)) = bound_pair {
        println!(
            "moved: {} -> {}",
            src_canon.display(),
            brain_bound.display()
        );
        println!(
            "bound: {} -> {} in ~/.mnemo/workspaces.json (keychain unlocks automatically)",
            ws_bound.display(),
            brain_bound.display()
        );
    } else {
        println!("moved: {} -> {}", src_canon.display(), final_dest.display());
        println!(
            "workspace: {} (using default in-workspace path; removed ~/.mnemo/workspaces.json entry)",
            bind_root.display()
        );
    }
    Ok(())
}

/// Strictly read-only diagnostic check for `~/.mnemo/workspaces.json`, appended
/// to `mnemo doctor` when the registry exists or fails symlink/parse checks.
pub fn workspaces_doctor_check() -> Option<DoctorCheck> {
    let reg_path = match workspaces::registry_path() {
        Ok(p) => p,
        Err(_) => return None,
    };
    if let Err(why) = workspaces::check_registry_paths_no_symlink() {
        return Some(DoctorCheck::new(
            "workspaces",
            DoctorStatus::Issue,
            1,
            why,
            Some("replace symlink with a real directory/file under ~/.mnemo/".into()),
        ));
    }
    if !reg_path.exists() {
        return None;
    }
    let entries = match workspaces::inspect_entries() {
        Ok(e) => e,
        Err(why) => {
            return Some(DoctorCheck::new(
                "workspaces",
                DoctorStatus::Issue,
                1,
                why,
                Some("fix or recreate ~/.mnemo/workspaces.json".into()),
            ));
        }
    };
    let mut stale = 0usize;
    let mut conflicts = 0usize;
    let mut invalid = 0usize;
    let mut details: Vec<String> = Vec::new();
    for e in &entries {
        match &e.state {
            WorkspaceBindingState::Ok => {}
            WorkspaceBindingState::Stale {
                missing_workspace,
                missing_brain,
            } => {
                stale += 1;
                let what = match (missing_workspace, missing_brain) {
                    (true, true) => "workspace & brain missing",
                    (true, false) => "workspace missing",
                    (false, true) => "brain missing",
                    (false, false) => "stale",
                };
                details.push(format!("{} -> {} ({what})", e.workspace, e.brain));
            }
            WorkspaceBindingState::DualBrainConflict { in_workspace_brain } => {
                conflicts += 1;
                details.push(format!(
                    "{}: conflict between {} and {}",
                    e.workspace, in_workspace_brain, e.brain
                ));
            }
            WorkspaceBindingState::BlockedHomeOrRoot => {
                invalid += 1;
                details.push(format!("{} (blocked home/root key)", e.workspace));
            }
            WorkspaceBindingState::Symlink { reason } => {
                invalid += 1;
                details.push(format!("{} ({reason})", e.workspace));
            }
        }
    }
    if conflicts > 0 || invalid > 0 {
        let total = conflicts + invalid + stale;
        return Some(DoctorCheck::new(
            "workspaces",
            DoctorStatus::Issue,
            total,
            format!(
                "{total} workspace registry problem(s) ({conflicts} conflict, {invalid} invalid, \
                 {stale} stale): {}",
                details.join("; ")
            ),
            Some("run `mnemo workspaces list` and `mnemo workspaces unbind` / `prune`".into()),
        ));
    }
    if stale > 0 {
        return Some(DoctorCheck::new(
            "workspaces",
            DoctorStatus::Warn,
            stale,
            format!(
                "{stale} stale binding(s) in ~/.mnemo/workspaces.json: {}",
                details.join("; ")
            ),
            Some("run `mnemo workspaces prune` to remove stale entries".into()),
        ));
    }
    Some(DoctorCheck::new(
        "workspaces",
        DoctorStatus::Ok,
        entries.len(),
        format!(
            "{} workspace binding(s) in ~/.mnemo/workspaces.json healthy",
            entries.len()
        ),
        None,
    ))
}
