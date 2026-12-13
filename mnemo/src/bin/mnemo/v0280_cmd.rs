//! v0.28.0 PR 3 (`v0280-3`, `REV-034.3`, `REV-034.4`, `REV-036.3`):
//! CLI subcommands for:
//! - `mnemo pinned [PATH] [--scope <name>] [--budget <bytes>] [--unlimited] [--format text|json]`
//! - `mnemo unpin [PATH] <ID|KEY>`
//! - `mnemo link <path> --role canonical [--scope <name>] [--note <text>]` / `list` / `remove`
//! - `mnemo render [PATH] (--prefix <p> | --pinned [--scope <s>]) [--columns ...] [--format markdown|csv] [--out <path>]`

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use mnemo_engine::{
    path_is_ignored, path_is_protected, render_memories, resolve_candidate_paths, MnemoIgnore,
    RenderColumn, RenderFilter, RenderFormat, RenderOptions, VisibilitySet,
};

use crate::inspect::Secret;
use crate::{detect_workspace_root, fmt, open_r, open_w, FlushNoting};

/// Output format for `mnemo pinned` and `mnemo link list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SimpleOutputFormat {
    Text,
    Json,
}

/// Output format for `mnemo render`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum RenderCliFormat {
    Markdown,
    Csv,
}

/// Subcommands under `mnemo link`.
#[derive(Subcommand, Debug)]
pub enum LinkCmd {
    /// List canonical external file links with stat-only status (`< 1 ms`, zero hashing).
    List {
        /// Filter by link scope.
        #[arg(long)]
        scope: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value = "text")]
        format: SimpleOutputFormat,
    },
    /// Remove a canonical external file link by repo-relative path or record ULID.
    Remove {
        /// Repo-relative path or canonical link ULID to remove.
        target: String,
    },
}

/// Execute `mnemo pinned`. Strictly read-only, honoring `VisibilitySet::DEFAULT`.
/// Fails loudly with `PinnedOverflow` when rendered bytes exceed `--budget`
/// (unless `--unlimited` is set).
pub fn run_pinned(
    path: &str,
    secret: &Secret,
    scope: Option<&str>,
    budget: Option<usize>,
    unlimited: bool,
    format: SimpleOutputFormat,
) -> Result<(), String> {
    let mut db = open_r(path, secret).map_err(fmt)?;
    let report = db
        .pinned_memories(scope, budget, unlimited, VisibilitySet::DEFAULT)
        .map_err(fmt)?;
    match format {
        SimpleOutputFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("serializing pinned report: {e}"))?
            );
        }
        SimpleOutputFormat::Text => {
            if report.items.is_empty() {
                match scope {
                    Some(s) => println!("0 pinned invariants in scope '{s}'"),
                    None => println!("0 pinned invariants"),
                }
            } else {
                println!("{}", report.rendered);
            }
        }
    }
    Ok(())
}

/// Execute `mnemo unpin`. Clears `_mnemo.pinned` and `_mnemo.pin_scope` on a live fact.
pub fn run_unpin(path: &str, secret: &Secret, id_or_key: &str) -> Result<(), String> {
    let mut db = open_w(path, secret, "unpin").map_err(fmt)?;
    let updated = db.set_pinned(id_or_key, false, Some(None)).map_err(fmt)?;
    db.flush_noting()?;
    println!("unpinned {}", updated.id);
    Ok(())
}

/// Execute `mnemo link` (`<path> --role canonical`, `list`, `remove`).
///
/// Note (SQLite WAL caveat): SQLite databases in WAL mode may write changes to
/// sibling `*.db-wal` / `*.db-shm` files before checkpointing into the main
/// `.db` file, so stat-only checks reflect main-file updates only.
pub fn run_link(
    brain_path: &str,
    secret: &Secret,
    cmd: Option<LinkCmd>,
    raw_path: Option<String>,
    role: String,
    scope: Option<String>,
    note: Option<String>,
) -> Result<(), String> {
    match cmd {
        Some(LinkCmd::List { scope, format }) => {
            let mut db = open_r(brain_path, secret).map_err(fmt)?;
            let items = db.canonical_links_stat(scope.as_deref()).map_err(fmt)?;
            match format {
                SimpleOutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&items)
                            .map_err(|e| format!("serializing links: {e}"))?
                    );
                }
                SimpleOutputFormat::Text => {
                    if items.is_empty() {
                        println!("0 canonical external links");
                    } else {
                        for item in &items {
                            let sc = item
                                .link
                                .scope
                                .as_deref()
                                .map(|s| format!(" (scope: {s})"))
                                .unwrap_or_default();
                            let nt = item
                                .link
                                .note
                                .as_deref()
                                .map(|n| format!(" — {n}"))
                                .unwrap_or_default();
                            println!(
                                "{} {} {}{}{}",
                                item.id,
                                item.state.badge(),
                                item.link.path,
                                sc,
                                nt
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        Some(LinkCmd::Remove { target }) => {
            let mut db = open_w(brain_path, secret, "link remove").map_err(fmt)?;
            let removed = db.unlink_canonical(&target).map_err(fmt)?;
            db.flush_noting()?;
            println!("removed {removed} canonical link(s) matching '{target}'");
            Ok(())
        }
        None => {
            let target_raw = raw_path.ok_or_else(|| {
                "usage: `mnemo link <PATH> --role canonical [--scope <NAME>] [--note <TEXT>]`, \
                 `mnemo link list`, or `mnemo link remove <PATH|ID>`"
                    .to_string()
            })?;
            // RB-028.2: resolve relative CLI path against current_dir() FIRST
            // so linking from a subdirectory targets and validates the exact
            // cwd-relative file rather than silently re-anchoring at ws_root.
            let target_resolved = {
                let t = target_raw.trim();
                let p = Path::new(t);
                if t.is_empty() || p.is_absolute() {
                    t.to_string()
                } else {
                    match std::env::current_dir() {
                        Ok(cwd) => {
                            let base = std::fs::canonicalize(&cwd).unwrap_or(cwd);
                            base.join(p).to_string_lossy().into_owned()
                        }
                        Err(_) => t.to_string(),
                    }
                }
            };
            let mut db = open_w(brain_path, secret, "link").map_err(fmt)?;
            let (id, rec) = db
                .link_canonical(&target_resolved, &role, scope.as_deref(), note.as_deref())
                .map_err(fmt)?;
            db.flush_noting()?;
            let hash_note = match &rec.sha256 {
                Some(h) => format!("sha256={}", &h[..12]),
                None => "stat-checked (>50 MiB)".to_string(),
            };
            println!(
                "{id}\tlinked\t{}\t{} bytes\t{hash_note}",
                rec.path, rec.size_bytes
            );
            Ok(())
        }
    }
}

/// Execute `mnemo render` (template-free Markdown/CSV projection with OWASP CSV
/// formula neutralization, `VisibilitySet::DEFAULT`, `sanitize_for_share`, and
/// atomic `--out` write refusing ignored/protected/symlink-escape targets).
#[allow(clippy::too_many_arguments)]
pub fn run_render(
    brain_path: &str,
    secret: &Secret,
    prefix: Option<String>,
    pinned: bool,
    scope: Option<String>,
    columns: Option<String>,
    format: RenderCliFormat,
    out_path: Option<String>,
) -> Result<(), String> {
    let filter = match (prefix, pinned) {
        (Some(_), true) => {
            return Err("render: pass either --prefix <PREFIX> or --pinned, not both".into());
        }
        (None, false) => {
            return Err("render: pass --prefix <PREFIX> or --pinned [--scope <NAME>]".into());
        }
        (Some(p), false) => {
            if scope.is_some() {
                return Err("render: --scope is only valid with --pinned".into());
            }
            RenderFilter::Prefix(p)
        }
        (None, true) => RenderFilter::Pinned { scope },
    };

    let cols = match columns.as_deref() {
        Some(raw) => RenderColumn::parse_list(raw).map_err(fmt)?,
        None => RenderColumn::DEFAULT_COLUMNS.to_vec(),
    };
    let fmt_kind = match format {
        RenderCliFormat::Markdown => RenderFormat::Markdown,
        RenderCliFormat::Csv => RenderFormat::Csv,
    };

    let mut db = open_r(brain_path, secret).map_err(fmt)?;
    let policy = db.privacy_policy().map_err(fmt)?;
    let res = render_memories(
        &mut db,
        &RenderOptions {
            filter,
            columns: cols,
            format: fmt_kind,
        },
    )
    .map_err(fmt)?;

    if let Some(target_raw) = out_path {
        let ws_root = detect_workspace_root();
        atomic_write_render_out(&target_raw, &res.output, &policy, ws_root.as_deref())?;
        eprintln!(
            "rendered {} row(s) to {}",
            res.rows,
            Path::new(&target_raw).display()
        );
    } else {
        print!("{}", res.output);
    }
    Ok(())
}

/// Atomically write rendered output to `target_raw` (temp file in same
/// directory + `sync_all` + `rename`), REFUSING `.mnemoignore`, inside-brain
/// `policy.ignore`, `policy.protect_read_only`, and symlink / `..` escapes
/// outside the workspace root (`REV-036.3`).
fn atomic_write_render_out(
    target_raw: &str,
    content: &str,
    policy: &mnemo_engine::PrivacyPolicy,
    ws_root: Option<&Path>,
) -> Result<(), String> {
    let trimmed = target_raw.trim();
    if trimmed.is_empty() {
        return Err("render: --out path must not be empty".into());
    }

    // RB-028.2: resolve relative `--out` paths against `std::env::current_dir()`
    // FIRST so the exact destination path written is the exact path checked
    // against `resolve_candidate_paths(ws_root, ...)`, `symlink_metadata`,
    // `path_is_ignored`, and `path_is_protected` (eliminating subdirectory
    // cwd vs ws_root bypasses!).
    let dest_abs = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("render --out: cannot determine current directory: {e}"))?;
        let base = std::fs::canonicalize(&cwd).unwrap_or(cwd);
        base.join(trimmed)
    };
    let dest_str = dest_abs.to_string_lossy().into_owned();

    // Refuse writing directly through a symlink leaf (in all cases).
    if let Ok(meta) = std::fs::symlink_metadata(&dest_abs) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "render --out refused: target '{trimmed}' is a symlink"
            ));
        }
    }

    // 1. Refuse symlink or `..` traversal escaping workspace root, plus ignore & protect_read_only.
    if let Some(root) = ws_root {
        let resolved = resolve_candidate_paths(Some(root), &dest_str);
        if resolved.escaped_root || resolved.in_root_escaped {
            return Err(format!(
                "render --out refused: target '{trimmed}' escapes workspace root via '..' or symlink"
            ));
        }
        let ws_ignore = MnemoIgnore::load_root(root);
        if let Some(rule) = path_is_ignored(policy, &ws_ignore, Some(root), &dest_str) {
            return Err(format!(
                "render --out refused by privacy policy: target '{trimmed}' matches ignored path rule ({rule})"
            ));
        }
        if let Some(rule) = path_is_protected(&policy.protect_read_only, Some(root), &dest_str) {
            return Err(format!(
                "render --out refused by privacy policy: target '{trimmed}' matches protect.read_only rule ({rule})"
            ));
        }
    } else {
        let ws_ignore = MnemoIgnore::default();
        if let Some(rule) = path_is_ignored(policy, &ws_ignore, None, &dest_str) {
            return Err(format!(
                "render --out refused by privacy policy: target '{trimmed}' matches ignored path rule ({rule})"
            ));
        }
        if let Some(rule) = path_is_protected(&policy.protect_read_only, None, &dest_str) {
            return Err(format!(
                "render --out refused by privacy policy: target '{trimmed}' matches protect.read_only rule ({rule})"
            ));
        }
    }

    let dest = dest_abs.as_path();
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        return Err(format!(
            "render --out: parent directory '{}' does not exist",
            parent.display()
        ));
    }

    let tmp_name = format!(
        ".mnemo-render-{}-{}.tmp",
        std::process::id(),
        ulid::Ulid::new()
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("render --out: write failed: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!(
            "render --out: atomic rename to '{}' failed: {e}",
            dest.display()
        ));
    }
    Ok(())
}
