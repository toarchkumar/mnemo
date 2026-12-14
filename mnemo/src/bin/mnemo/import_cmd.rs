//! v0.23.0 (`REV-026.4`, `REV-018.3`): `mnemo import` supporting JSONL (default,
//! 100% backward-compatible), Claude Code auto-memory (`--from claude-memory`),
//! and Markdown files / directories (`--from markdown`).
//!
//! Key guarantees:
//! - Deterministic keys (`import.claude.<stem>` / `import.md.<relpath-slug>`,
//!   customizable via `--prefix`) make re-runs strictly idempotent (`Unchanged`
//!   when identical, `Superseded` when edited).
//! - Every imported entry passes through `mnemo_engine::redact::secrets` before
//!   writing or reporting.
//! - `--dry-run` opens strictly read-only (`open_r`) with zero file mutations
//!   and zero `wal_seq` advancement, and never starts the embedder.
//! - Real writes pre-check unchanged keys read-only, batch-embed only
//!   added/updated entries while unlocked (`embed_first`), then take one
//!   exclusive write lock (`open_w`) to write and flush.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use mnemo_engine::{
    path_is_ignored, redact, Memory, MemoryType, MnemoIgnore, PolicyMode, PrivacyPolicy,
    WriteOutcome, MNEMO_META_NS,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::inspect::Secret;
use crate::{
    embed_first, fmt, memory_from_json, new_embedder, open_r, open_w, project, FlushNoting,
};

/// Maximum bytes read from a single `.md` file during import.
const MAX_MD_FILE_BYTES: u64 = 1024 * 1024;
/// Maximum number of `.md` files scanned in a directory walk.
const MAX_MD_FILES: usize = 500;
/// Maximum total entries produced in a single import invocation.
const MAX_IMPORT_ENTRIES: usize = 2000;
/// Maximum directory walk recursion depth.
const MAX_WALK_DEPTH: usize = 16;

/// Directory names skipped during `--from markdown` directory walks.
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".hg",
    ".svn",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
];

/// Source format for `mnemo import`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ImportFrom {
    /// JSON Lines file (`{"content": ..., "vector": [...]}`).
    Jsonl,
    /// Claude Code auto-memory (`~/.claude/projects/<encoded>/memory`).
    #[value(name = "claude-memory")]
    ClaudeMemory,
    /// Single Markdown file (H2-split when >1 H2 section) or directory of `.md` files.
    Markdown,
}

impl ImportFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jsonl => "jsonl",
            Self::ClaudeMemory => "claude-memory",
            Self::Markdown => "markdown",
        }
    }
}

/// Output format for `mnemo import`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ImportFormat {
    /// Human-readable summary.
    Text,
    /// Machine-readable JSON report.
    Json,
}

/// All options for `mnemo import`.
pub struct Opts {
    pub path: String,
    pub file: Option<String>,
    pub from: ImportFrom,
    pub prefix: Option<String>,
    pub dry_run: bool,
    pub format: ImportFormat,
    pub agent: Option<String>,
    pub embed_cmd: Option<String>,
    pub embed_name: Option<String>,
    pub embed_normalize: bool,
    pub embed_query: Option<String>,
    pub embed_timeout: u64,
    pub secret: Secret,
    pub moved: bool,
}

#[derive(Debug, Serialize)]
pub struct ImportReport {
    pub from: String,
    pub source: String,
    pub brain: String,
    pub dry_run: bool,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
    pub redacted_secrets: usize,
    pub items: Vec<ImportItemReport>,
}

#[derive(Debug, Serialize)]
pub struct ImportItemReport {
    pub key: String,
    pub source_file: String,
    pub memory_type: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub redacted_secrets: usize,
}

#[derive(Debug, Clone)]
struct Candidate {
    key: String,
    source_file: String,
    content: String,
    memory_type: MemoryType,
    metadata: Map<String, Value>,
    redacted_secrets: usize,
}

#[derive(Debug, Clone)]
struct SkippedFile {
    source_file: String,
    reason: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Frontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub claude_type: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlannedAction {
    Add,
    Update,
    Unchanged,
}

/// Entry point for `mnemo import`.
pub fn run(opts: Opts) -> Result<(), String> {
    if let Some(a) = &opts.agent {
        if !mnemo_engine::valid_agent_id(a) {
            return Err(format!(
                "--agent {a:?}: 1 to 64 of letters, digits, '.', '_' and '-'"
            ));
        }
    }

    match opts.from {
        ImportFrom::Jsonl => run_jsonl(opts),
        ImportFrom::ClaudeMemory | ImportFrom::Markdown => run_structured(opts),
    }
}

/// Determine the workspace root for root-only `.mnemoignore` resolution during
/// `mnemo import`. Prefers git toplevel of `source` (or its parent), else the
/// source directory itself, else current directory.
fn import_ignore_root(source: &Path) -> Option<PathBuf> {
    let dir = if source.is_dir() {
        source.to_path_buf()
    } else {
        source
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())?
    };
    if let Ok(top) = project::toplevel(&dir) {
        return Some(top);
    }
    Some(dir)
}

/// Apply inside-brain privacy policy text rules + default secret redaction
/// during structured import (`--from markdown` / `--from claude-memory`).
///
/// - When `policy.secrets == PolicyMode::Reject`, rejects secrets BEFORE
///   redacting so `Reject` is never silently downgraded to redaction.
/// - Otherwise preserves v0.23.0 default secret redaction AND enforces active
///   `policy.pii` / `policy.custom_mode` (`Reject` or `Redact`).
fn apply_import_text_policy(raw: &str, policy: &PrivacyPolicy) -> Result<(String, usize), String> {
    // 1. Evaluate `Reject` rules first so reject-mode secrets/PII/custom
    //    patterns fail with class-name-only errors instead of being silently redacted.
    let reject_only = PrivacyPolicy {
        secrets: if policy.secrets == PolicyMode::Reject {
            PolicyMode::Reject
        } else {
            PolicyMode::Off
        },
        pii: if policy.pii == PolicyMode::Reject {
            PolicyMode::Reject
        } else {
            PolicyMode::Off
        },
        custom_mode: if policy.custom_mode == PolicyMode::Reject {
            PolicyMode::Reject
        } else {
            PolicyMode::Off
        },
        custom_patterns: policy.custom_patterns.clone(),
        ignore: Vec::new(),
        protect_read_only: Vec::new(),
    };
    let check = reject_only.evaluate_text(raw);
    if !check.rejected_classes.is_empty() {
        return Err(PrivacyPolicy::format_reject_error(&check.rejected_classes).to_string());
    }

    // 2. Always redact built-in dev secrets (v0.23.0 invariant), plus redact
    //    PII / custom patterns when configured in `Redact` mode.
    let r_sec = redact::secrets(raw);
    let mut total = r_sec.total();
    let mut text = r_sec.text.into_owned();

    let redact_extra = PrivacyPolicy {
        secrets: PolicyMode::Off,
        pii: if policy.pii == PolicyMode::Redact {
            PolicyMode::Redact
        } else {
            PolicyMode::Off
        },
        custom_mode: if policy.custom_mode == PolicyMode::Redact {
            PolicyMode::Redact
        } else {
            PolicyMode::Off
        },
        custom_patterns: policy.custom_patterns.clone(),
        ignore: Vec::new(),
        protect_read_only: Vec::new(),
    };
    if redact_extra.has_text_rules() {
        let out = redact_extra.evaluate_text(&text);
        total += out.redacted_count;
        text = out.text;
    }
    Ok((text, total))
}

/// Legacy JSONL import (100% backward-compatible with pre-v0.23.0).
fn run_jsonl(opts: Opts) -> Result<(), String> {
    let file = opts.file.ok_or_else(|| {
        "`import` with `--from jsonl` requires both <PATH> and <FILE>: `mnemo import <PATH> <FILE>`"
            .to_string()
    })?;
    // Enforce union(brain_policy.ignore, workspace_.mnemoignore) on source file
    // and check policy.privacy on every record (including on --dry-run!).
    let (policy, ignore_root, ws_ignore) = {
        let mut ro = open_r(&opts.path, &opts.secret).map_err(fmt)?;
        let pol = ro.privacy_policy().map_err(fmt)?;
        let root = import_ignore_root(Path::new(&file));
        let ws = root
            .as_deref()
            .map(MnemoIgnore::load_root)
            .unwrap_or_default();
        (pol, root, ws)
    };
    if let Some(rule) = path_is_ignored(&policy, &ws_ignore, ignore_root.as_deref(), &file) {
        return Err(format!(
            "import blocked by privacy policy: source file '{file}' matches ignored path rule ({rule})"
        ));
    }
    // Read the input before taking the lock, then one exclusive hold
    // through the lock layer (12.4, RB-007.4) for the whole import.
    let text = std::fs::read_to_string(&file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let mut parsed = Vec::new();
    let mut skipped = 0usize;
    let mut redacted_total = 0usize;
    for (lineno, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            skipped += 1;
            continue;
        }
        let mut m = memory_from_json(line).map_err(|e| format!("line {}: {e}", lineno + 1))?;
        if policy.has_text_rules() {
            let out = policy.evaluate_text(&m.content);
            if !out.rejected_classes.is_empty() {
                return Err(format!(
                    "line {}: {}",
                    lineno + 1,
                    PrivacyPolicy::format_reject_error(&out.rejected_classes)
                ));
            }
            if out.redacted_count > 0 {
                redacted_total += out.redacted_count;
                m.content = out.text;
            }
        }
        parsed.push(m);
    }

    if opts.dry_run {
        let count = parsed.len();
        match opts.format {
            ImportFormat::Text => {
                println!(
                    "dry run: would import {count} memories into {} (skipped {skipped})",
                    opts.path
                );
            }
            ImportFormat::Json => {
                let report = ImportReport {
                    from: ImportFrom::Jsonl.as_str().to_string(),
                    source: file,
                    brain: opts.path,
                    dry_run: true,
                    added: count,
                    updated: 0,
                    unchanged: 0,
                    skipped,
                    redacted_secrets: redacted_total,
                    items: Vec::new(),
                };
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report)
                        .map_err(|e| format!("serializing report: {e}"))?
                );
            }
        }
        return Ok(());
    }

    let mut db = open_w(&opts.path, &opts.secret, "import").map_err(fmt)?;
    if let Some(root) = ignore_root {
        db.set_workspace_root(Some(root));
    }
    let mut count = 0usize;
    for m in parsed {
        db.remember(m).map_err(fmt)?;
        count += 1;
    }
    db.flush_noting()?;
    match opts.format {
        ImportFormat::Text => println!("imported {count} memories into {}", opts.path),
        ImportFormat::Json => {
            let report = ImportReport {
                from: ImportFrom::Jsonl.as_str().to_string(),
                source: file,
                brain: opts.path,
                dry_run: false,
                added: count,
                updated: 0,
                unchanged: 0,
                skipped,
                redacted_secrets: redacted_total,
                items: Vec::new(),
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("serializing report: {e}"))?
            );
        }
    }
    Ok(())
}

/// Keyed, redacted, idempotent import for `--from claude-memory` and `--from markdown`.
fn run_structured(opts: Opts) -> Result<(), String> {
    let default_prefix = match opts.from {
        ImportFrom::ClaudeMemory => "import.claude",
        ImportFrom::Markdown => "import.md",
        ImportFrom::Jsonl => unreachable!(),
    };
    let prefix = match opts.prefix.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim().trim_matches('.');
            if trimmed.is_empty() {
                return Err("--prefix must not be empty".into());
            }
            trimmed.to_string()
        }
        None => default_prefix.to_string(),
    };

    let source_path = match opts.from {
        ImportFrom::ClaudeMemory => match opts.file.as_deref() {
            Some(p) => PathBuf::from(p),
            None => discover_claude_memory_dir(opts.moved)?,
        },
        ImportFrom::Markdown => {
            let f = opts.file.as_deref().ok_or_else(|| {
                "`import --from markdown` requires a source <FILE> or directory".to_string()
            })?;
            PathBuf::from(f)
        }
        ImportFrom::Jsonl => unreachable!(),
    };

    // Load inside-brain privacy policy + root-only workspace `.mnemoignore`
    // BEFORE reading source files so ignored files/symlinks are never read.
    let (policy, ignore_root, ws_ignore) = {
        let mut ro = open_r(&opts.path, &opts.secret).map_err(fmt)?;
        let pol = ro.privacy_policy().map_err(fmt)?;
        let root = import_ignore_root(&source_path);
        let ws = root
            .as_deref()
            .map(MnemoIgnore::load_root)
            .unwrap_or_default();
        (pol, root, ws)
    };

    let (candidates, skipped_files) = match opts.from {
        ImportFrom::ClaudeMemory => load_claude_memory(
            &source_path,
            &prefix,
            &policy,
            &ws_ignore,
            ignore_root.as_deref(),
        )?,
        ImportFrom::Markdown => load_markdown(
            &source_path,
            &prefix,
            &policy,
            &ws_ignore,
            ignore_root.as_deref(),
        )?,
        ImportFrom::Jsonl => unreachable!(),
    };

    // Phase 1: strictly read-only pre-check to resolve default agent and classify
    // each candidate as Add / Update / Unchanged without mutating the brain or
    // starting the embedder.
    let (agent, plans, existing_ids) = {
        let mut ro = open_r(&opts.path, &opts.secret).map_err(fmt)?;
        let dims = ro.dimensions();
        let agent = match opts.agent.clone() {
            Some(a) => Some(a),
            None => ro.default_agent().map_err(fmt)?,
        };
        let mut plans = Vec::with_capacity(candidates.len());
        let mut existing_ids = Vec::with_capacity(candidates.len());
        for cand in &candidates {
            let live = ro
                .history(&cand.key, agent.as_deref())
                .map_err(fmt)?
                .into_iter()
                .next();
            let probe = build_memory(cand, vec![0.0; dims], agent.as_deref());
            match live {
                None => {
                    plans.push(PlannedAction::Add);
                    existing_ids.push(None);
                }
                Some(prev) => {
                    if same_user_fields(&probe, &prev) {
                        plans.push(PlannedAction::Unchanged);
                        existing_ids.push(Some(prev.id.to_string()));
                    } else {
                        plans.push(PlannedAction::Update);
                        existing_ids.push(Some(prev.id.to_string()));
                    }
                }
            }
        }
        (agent, plans, existing_ids)
    };

    let mut report = ImportReport {
        from: opts.from.as_str().to_string(),
        source: source_path.display().to_string(),
        brain: opts.path.clone(),
        dry_run: opts.dry_run,
        added: 0,
        updated: 0,
        unchanged: 0,
        skipped: skipped_files.len(),
        redacted_secrets: candidates.iter().map(|c| c.redacted_secrets).sum(),
        items: Vec::with_capacity(candidates.len() + skipped_files.len()),
    };

    for sf in &skipped_files {
        report.items.push(ImportItemReport {
            key: String::new(),
            source_file: sf.source_file.clone(),
            memory_type: String::new(),
            status: "skipped".to_string(),
            id: None,
            reason: Some(sf.reason.clone()),
            redacted_secrets: 0,
        });
    }

    let to_write_indices: Vec<usize> = plans
        .iter()
        .enumerate()
        .filter_map(|(i, p)| matches!(p, PlannedAction::Add | PlannedAction::Update).then_some(i))
        .collect();

    if opts.dry_run || to_write_indices.is_empty() {
        for (i, cand) in candidates.iter().enumerate() {
            let (status, id) = match plans[i] {
                PlannedAction::Add => {
                    report.added += 1;
                    ("added", None)
                }
                PlannedAction::Update => {
                    report.updated += 1;
                    ("updated", existing_ids[i].clone())
                }
                PlannedAction::Unchanged => {
                    report.unchanged += 1;
                    ("unchanged", existing_ids[i].clone())
                }
            };
            report.items.push(ImportItemReport {
                key: cand.key.clone(),
                source_file: cand.source_file.clone(),
                memory_type: cand.memory_type.as_str().to_string(),
                status: status.to_string(),
                id,
                reason: None,
                redacted_secrets: cand.redacted_secrets,
            });
        }
        print_report(&report, opts.format)?;
        return Ok(());
    }

    // Phase 2: embed only the candidates that need to be added or updated, while
    // unlocked (12.4 slow work first).
    let texts: Vec<&str> = to_write_indices
        .iter()
        .map(|&i| candidates[i].content.as_str())
        .collect();
    let query = opts.embed_query.as_deref().unwrap_or_default();
    let (mut db, vectors) = match embed_first(
        &opts.path,
        opts.embed_cmd.as_deref(),
        opts.embed_name.as_deref(),
        opts.embed_normalize,
        opts.embed_timeout,
        query,
        &texts,
    )? {
        Some((embedder, vectors)) => {
            let mut db = open_w(&opts.path, &opts.secret, "import").map_err(fmt)?;
            db.set_embedder(embedder).map_err(fmt)?;
            (db, vectors)
        }
        None => {
            let mut db = open_w(&opts.path, &opts.secret, "import").map_err(fmt)?;
            let embedder = new_embedder(
                opts.embed_cmd.as_deref(),
                opts.embed_name.as_deref(),
                opts.embed_normalize,
                opts.embed_timeout,
                query,
                Some(db.dimensions()),
            )?;
            db.set_embedder(embedder).map_err(fmt)?;
            let vectors = db
                .embedder()
                .ok_or_else(|| "no embedder registered".to_string())?
                .embed(&texts)
                .map_err(fmt)?;
            (db, vectors)
        }
    };

    if vectors.len() != to_write_indices.len() {
        return Err(format!(
            "embedder returned {} vectors for {} entries",
            vectors.len(),
            to_write_indices.len()
        ));
    }

    let mut vector_by_idx: BTreeMap<usize, Vec<f32>> =
        to_write_indices.into_iter().zip(vectors).collect();

    let mut wrote_any = false;
    for (i, cand) in candidates.iter().enumerate() {
        if let Some(vec) = vector_by_idx.remove(&i) {
            let mem = build_memory(cand, vec, agent.as_deref());
            let (id, outcome) = db.remember_keyed(mem, &cand.key).map_err(fmt)?;
            let status = match outcome {
                WriteOutcome::Added => {
                    report.added += 1;
                    wrote_any = true;
                    "added"
                }
                WriteOutcome::Superseded | WriteOutcome::Updated => {
                    report.updated += 1;
                    wrote_any = true;
                    "updated"
                }
                WriteOutcome::Unchanged => {
                    report.unchanged += 1;
                    "unchanged"
                }
            };
            report.items.push(ImportItemReport {
                key: cand.key.clone(),
                source_file: cand.source_file.clone(),
                memory_type: cand.memory_type.as_str().to_string(),
                status: status.to_string(),
                id: Some(id.to_string()),
                reason: None,
                redacted_secrets: cand.redacted_secrets,
            });
        } else {
            report.unchanged += 1;
            report.items.push(ImportItemReport {
                key: cand.key.clone(),
                source_file: cand.source_file.clone(),
                memory_type: cand.memory_type.as_str().to_string(),
                status: "unchanged".to_string(),
                id: existing_ids[i].clone(),
                reason: None,
                redacted_secrets: cand.redacted_secrets,
            });
        }
    }

    if wrote_any {
        db.flush_noting()?;
    }

    print_report(&report, opts.format)?;
    Ok(())
}

fn print_report(report: &ImportReport, format: ImportFormat) -> Result<(), String> {
    match format {
        ImportFormat::Json => {
            println!(
                "{}",
                serde_json::to_string_pretty(report)
                    .map_err(|e| format!("serializing report: {e}"))?
            );
        }
        ImportFormat::Text => {
            let prefix = if report.dry_run { "dry run: " } else { "" };
            println!(
                "{prefix}import from {} ({}): added {}, updated {}, unchanged {}, skipped {}, redacted_secrets {}",
                report.from,
                report.source,
                report.added,
                report.updated,
                report.unchanged,
                report.skipped,
                report.redacted_secrets
            );
            for item in &report.items {
                if item.status == "skipped" {
                    let reason = item.reason.as_deref().unwrap_or("skipped");
                    println!("  skip  {} ({reason})", item.source_file);
                } else {
                    let redact_note = if item.redacted_secrets > 0 {
                        format!(" [redacted {}]", item.redacted_secrets)
                    } else {
                        String::new()
                    };
                    println!(
                        "  {:9} {} ({}, {}){}",
                        item.status, item.key, item.memory_type, item.source_file, redact_note
                    );
                }
            }
        }
    }
    Ok(())
}

fn build_memory(cand: &Candidate, vector: Vec<f32>, agent: Option<&str>) -> Memory {
    let mut mem = Memory::new(cand.content.clone(), cand.memory_type, vector);
    if let Some(a) = agent {
        mem = mem.with_agent(a.to_string());
    }
    for (k, v) in &cand.metadata {
        mem.metadata.insert(k.clone(), v.clone());
    }
    mem
}

/// Compare all user-visible non-vector fields matching `Mnemo::is_identical_keyed_write`
/// (with `inherit_levels`, since imported memories do not override `_mnemo.*` keys).
fn same_user_fields(incoming: &Memory, live: &Memory) -> bool {
    if incoming.content != live.content {
        return false;
    }
    if incoming.memory_type != live.memory_type {
        return false;
    }
    if (incoming.importance - live.importance).abs() > f32::EPSILON {
        return false;
    }
    let strip = |m: &Map<String, Value>| -> Map<String, Value> {
        m.iter()
            .filter(|(k, _)| !k.starts_with(MNEMO_META_NS))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    strip(&incoming.metadata) == strip(&live.metadata)
}

/// Encode a project path the way Claude Code encodes `~/.claude/projects/<encoded>`:
/// every non-alphanumeric character (including `/`, `\`, `:`, `.`, `_`, spaces)
/// becomes `-`, after stripping any Windows verbatim prefix (`\\?\`) and trailing
/// path separators.
///
/// Example: `/Users/x/mnemo.nosync` -> `-Users-x-mnemo-nosync`.
pub(crate) fn encode_claude_project_dir(path: &Path) -> String {
    let plain = project::plain(path.to_path_buf());
    let mut raw = plain.to_string_lossy().into_owned();
    while raw.len() > 1 && (raw.ends_with('/') || raw.ends_with('\\')) {
        raw.pop();
    }
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Count non-symlink Markdown files in `~/.claude/projects/<encoded>/memory`
/// for `root` (checking canonical and plain forms of `root`, read-only metadata,
/// `<1ms`). Used by `onboard` to suggest `mnemo import --from claude-memory --dry-run`
/// on freshly created project brains (`v0.29.1`).
pub(crate) fn count_claude_memory_notes(home: &Path, root: &Path) -> usize {
    let projects_root = home.join(".claude").join("projects");
    let mut roots: Vec<PathBuf> = Vec::with_capacity(2);
    if let Ok(canon) = std::fs::canonicalize(root) {
        let p = project::plain(canon);
        if !roots.contains(&p) {
            roots.push(p);
        }
    }
    let plain = project::plain(root.to_path_buf());
    if !roots.contains(&plain) {
        roots.push(plain);
    }
    for r in &roots {
        let dir = projects_root
            .join(encode_claude_project_dir(r))
            .join("memory");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let count = rd
            .flatten()
            .filter(|e| {
                let path = e.path();
                std::fs::symlink_metadata(&path)
                    .map(|m| !m.file_type().is_symlink() && m.is_file())
                    .unwrap_or(false)
                    && is_markdown_file(&path)
            })
            .count();
        if count > 0 {
            return count;
        }
    }
    0
}

fn user_home_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    if let Some(h) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(h));
    }
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(h));
    }
    #[cfg(not(windows))]
    if let Some(h) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(h));
    }
    Err("cannot determine home directory ($HOME / $USERPROFILE not set)".into())
}

/// Auto-discover `~/.claude/projects/<encoded>/memory` for the current repo / directory.
fn discover_claude_memory_dir(moved: bool) -> Result<PathBuf, String> {
    let home = user_home_dir()?;
    let (start, _) = project::start_dir(moved)?;
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        let p = project::plain(p);
        if !roots.contains(&p) {
            roots.push(p);
        }
    };

    if let Ok(top) = project::toplevel(&start) {
        if let Ok(canon) = std::fs::canonicalize(&top) {
            push_unique(canon);
        }
        push_unique(top);
    }
    if let Ok(canon) = std::fs::canonicalize(&start) {
        push_unique(canon);
    }
    push_unique(start);

    let projects_root = home.join(".claude").join("projects");
    let mut tried = Vec::new();
    for root in &roots {
        let encoded = encode_claude_project_dir(root);
        let candidate = projects_root.join(&encoded).join("memory");
        if candidate.is_dir() {
            return Ok(candidate);
        }
        tried.push(candidate);
    }

    let primary = tried
        .first()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| projects_root.display().to_string());
    Err(format!(
        "no Claude Code memory directory found at {primary}; pass an explicit path to \
         `mnemo import --from claude-memory [PATH] <DIR>`"
    ))
}

/// Load entries from a Claude Code memory directory (or a single `.md` file).
fn load_claude_memory(
    source: &Path,
    prefix: &str,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
    ignore_root: Option<&Path>,
) -> Result<(Vec<Candidate>, Vec<SkippedFile>), String> {
    if !source.exists() {
        return Err(format!("source path does not exist: {}", source.display()));
    }

    let mut md_files: Vec<PathBuf> = Vec::new();
    if source.is_file() {
        md_files.push(source.to_path_buf());
    } else if source.is_dir() {
        let rd = std::fs::read_dir(source)
            .map_err(|e| format!("cannot read directory {}: {e}", source.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("reading {}: {e}", source.display()))?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("stat {}: {e}", path.display()))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if is_markdown_file(&path) {
                md_files.push(path);
            }
        }
        md_files.sort();
    } else {
        return Err(format!(
            "source path is neither a file nor a directory: {}",
            source.display()
        ));
    }

    let has_sibling_topics = md_files.iter().any(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| !n.eq_ignore_ascii_case("MEMORY.md"))
    });

    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    let mut used_keys: HashSet<String> = HashSet::new();

    if md_files.len() > MAX_MD_FILES {
        for overflow in md_files.split_off(MAX_MD_FILES) {
            let file_name = overflow
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("memory.md")
                .to_string();
            skipped.push(SkippedFile {
                source_file: file_name,
                reason: format!("exceeds {MAX_MD_FILES} file limit"),
            });
        }
    }

    for path in md_files {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("memory.md")
            .to_string();
        if let Some(rule) = path_is_ignored(policy, ws_ignore, ignore_root, &path.to_string_lossy())
        {
            skipped.push(SkippedFile {
                source_file: file_name,
                reason: format!("ignored by privacy policy ({rule})"),
            });
            continue;
        }
        if candidates.len() >= MAX_IMPORT_ENTRIES {
            skipped.push(SkippedFile {
                source_file: file_name,
                reason: format!("exceeds {MAX_IMPORT_ENTRIES} entry limit"),
            });
            continue;
        }
        let meta = std::fs::metadata(&path).map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.len() > MAX_MD_FILE_BYTES {
            skipped.push(SkippedFile {
                source_file: file_name,
                reason: format!("exceeds {} byte limit", MAX_MD_FILE_BYTES),
            });
            continue;
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let (fm, body) = parse_frontmatter(&raw);

        let is_memory_index = file_name.eq_ignore_ascii_case("MEMORY.md");
        let effective_body = if is_memory_index && has_sibling_topics {
            match filter_memory_index(body) {
                Some(prose) => prose,
                None => {
                    skipped.push(SkippedFile {
                        source_file: file_name,
                        reason: "MEMORY.md index-only (sibling topic files present)".to_string(),
                    });
                    continue;
                }
            }
        } else {
            body.trim().to_string()
        };

        let Some(cand) = build_claude_candidate(
            &file_name,
            &path,
            prefix,
            fm,
            &effective_body,
            policy,
            &mut used_keys,
        )?
        else {
            skipped.push(SkippedFile {
                source_file: file_name,
                reason: "empty content".to_string(),
            });
            continue;
        };
        candidates.push(cand);
    }

    Ok((candidates, skipped))
}

fn build_claude_candidate(
    file_name: &str,
    path: &Path,
    prefix: &str,
    fm: Frontmatter,
    body: &str,
    policy: &PrivacyPolicy,
    used_keys: &mut HashSet<String>,
) -> Result<Option<Candidate>, String> {
    let mut total_redacted = 0usize;

    let clean_name = match fm.name.as_deref() {
        Some(s) => {
            let (t, n) = apply_import_text_policy(s.trim(), policy)?;
            total_redacted += n;
            Some(t)
        }
        None => None,
    };
    let clean_desc = match fm.description.as_deref() {
        Some(s) => {
            let (t, n) = apply_import_text_policy(s.trim(), policy)?;
            total_redacted += n;
            Some(t)
        }
        None => None,
    };
    let clean_body = {
        let (t, n) = apply_import_text_policy(body.trim(), policy)?;
        total_redacted += n;
        t
    };

    let content = compose_claude_content(clean_name.as_deref(), clean_desc.as_deref(), &clean_body);
    if content.trim().is_empty() {
        return Ok(None);
    }

    let memory_type = claude_type_to_memory_type(fm.claude_type.as_deref());
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("memory");
    let stem_slug = slugify_segment(stem);
    let base_key = format!("{prefix}.{stem_slug}");
    let key = dedup_key(base_key, used_keys);

    let mut metadata = Map::new();
    metadata.insert(
        "imported_from".to_string(),
        Value::String("claude-memory".to_string()),
    );
    metadata.insert(
        "source_file".to_string(),
        Value::String(file_name.to_string()),
    );
    let clean_claude_type = match fm.claude_type.as_deref() {
        Some(s) => {
            let (t, n) = apply_import_text_policy(s.trim(), policy)?;
            total_redacted += n;
            Some(t)
        }
        None => None,
    };
    if let Some(ct) = clean_claude_type.filter(|s| !s.is_empty()) {
        metadata.insert("claude_type".to_string(), Value::String(ct));
    }
    if let Some(n) = clean_name.filter(|s| !s.is_empty()) {
        metadata.insert("name".to_string(), Value::String(n));
    }
    if let Some(d) = clean_desc.filter(|s| !s.is_empty()) {
        metadata.insert("description".to_string(), Value::String(d));
    }

    Ok(Some(Candidate {
        key,
        source_file: file_name.to_string(),
        content,
        memory_type,
        metadata,
        redacted_secrets: total_redacted,
    }))
}

fn compose_claude_content(name: Option<&str>, description: Option<&str>, body: &str) -> String {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    let desc = description.map(str::trim).filter(|s| !s.is_empty());
    let body = body.trim();

    let header = match (name, desc) {
        (Some(n), Some(d)) => Some(format!("{n} — {d}")),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(d)) => Some(d.to_string()),
        (None, None) => None,
    };

    match (header, body.is_empty()) {
        (Some(h), true) => h,
        (Some(h), false) => {
            // Avoid duplicating the header if body already begins with the name.
            if name.is_some_and(|n| body.starts_with(n)) {
                body.to_string()
            } else {
                format!("{h}\n\n{body}")
            }
        }
        (None, true) => String::new(),
        (None, false) => body.to_string(),
    }
}

/// Map Claude Code memory frontmatter `type` to MNemo `MemoryType`.
pub(crate) fn claude_type_to_memory_type(claude_type: Option<&str>) -> MemoryType {
    match claude_type
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("feedback") => MemoryType::Procedural,
        Some("project") => MemoryType::Episodic,
        Some("user") | Some("reference") => MemoryType::Semantic,
        _ => MemoryType::Semantic,
    }
}

/// Parse optional YAML frontmatter (`--- ... ---`), supporting BOTH nested
/// `metadata.type` (plus `metadata.name`/`metadata.description`) AND top-level
/// `type`/`name`/`description`. Nested `metadata.*` takes precedence when both
/// are present.
pub(crate) fn parse_frontmatter(raw: &str) -> (Frontmatter, &str) {
    let input = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let Some(rest) = strip_yaml_fence_line(input, "---") else {
        return (Frontmatter::default(), input);
    };

    let mut fm_end: Option<usize> = None;
    let mut body_start: usize = rest.len();
    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            fm_end = Some(offset);
            body_start = offset + line.len();
            break;
        }
        offset += line.len();
    }

    let Some(end) = fm_end else {
        return (Frontmatter::default(), input);
    };

    let yaml = &rest[..end];
    let body = &rest[body_start..];
    let mut fm = Frontmatter::default();
    let mut top_name: Option<String> = None;
    let mut top_desc: Option<String> = None;
    let mut top_type: Option<String> = None;
    let mut meta_name: Option<String> = None;
    let mut meta_desc: Option<String> = None;
    let mut meta_type: Option<String> = None;

    let mut in_metadata = false;
    let mut metadata_indent: usize = 0;

    for raw_line in yaml.lines() {
        let trimmed_end = raw_line.trim_end();
        let trimmed = trimmed_end.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = trimmed_end.len() - trimmed.len();
        if in_metadata && indent <= metadata_indent {
            in_metadata = false;
        }

        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = unquote_yaml_scalar(v.trim());

        if !in_metadata && indent == 0 {
            if key == "metadata" && val.is_empty() {
                in_metadata = true;
                metadata_indent = indent;
                continue;
            }
            if !val.is_empty() {
                match key {
                    "name" => top_name = Some(val),
                    "description" => top_desc = Some(val),
                    "type" => top_type = Some(val),
                    _ => {}
                }
            }
        } else if in_metadata && !val.is_empty() {
            match key {
                "name" => meta_name = Some(val),
                "description" => meta_desc = Some(val),
                "type" => meta_type = Some(val),
                _ => {}
            }
        }
    }

    fm.name = meta_name.or(top_name);
    fm.description = meta_desc.or(top_desc);
    fm.claude_type = meta_type.or(top_type);
    (fm, body)
}

fn strip_yaml_fence_line<'a>(input: &'a str, fence: &str) -> Option<&'a str> {
    let line_end = input.find('\n').unwrap_or(input.len());
    let first = input[..line_end].trim_end_matches('\r').trim();
    if first == fence {
        if line_end < input.len() {
            Some(&input[line_end + 1..])
        } else {
            Some("")
        }
    } else {
        None
    }
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    // Strip trailing inline `# comment` when preceded by whitespace.
    let mut prev_ws = false;
    for (idx, ch) in s.char_indices() {
        if ch == '#' && prev_ws {
            return s[..idx].trim_end().to_string();
        }
        prev_ws = ch.is_whitespace();
    }
    s.to_string()
}

/// Filter `MEMORY.md` when sibling `*.md` topic files exist:
/// drop pure bullet-link index lines (`- [Title](topic.md)...`), and return
/// `None` if no standalone non-heading prose remains.
pub(crate) fn filter_memory_index(body: &str) -> Option<String> {
    let mut kept: Vec<&str> = Vec::new();
    let mut has_prose = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if is_md_bullet_link(trimmed) {
            continue;
        }
        if !trimmed.is_empty() && !is_markdown_heading(trimmed) {
            has_prose = true;
        }
        kept.push(line);
    }

    if !has_prose {
        return None;
    }

    // Collapse runs of more than 2 blank lines and trim outer blank lines.
    let mut out = Vec::with_capacity(kept.len());
    let mut blank_run = 0usize;
    for line in kept {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push("");
            }
        } else {
            blank_run = 0;
            out.push(line);
        }
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    let joined = out.join("\n");
    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

fn is_markdown_heading(trimmed: &str) -> bool {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    hashes > 0 && hashes <= 6 && trimmed[hashes..].starts_with(' ')
}

/// Match a pure bullet-link index line pointing to a `.md` file, e.g.:
/// `- [Title](file.md)`, `* [Title](./sub/file.md) — summary`, `1. [Title](a.md): note`.
pub(crate) fn is_md_bullet_link(trimmed: &str) -> bool {
    let after_bullet = if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        rest.trim_start()
    } else {
        let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && trimmed[digits..].starts_with(". ") {
            trimmed[digits + 2..].trim_start()
        } else {
            return false;
        }
    };

    let Some(rest) = after_bullet.strip_prefix('[') else {
        return false;
    };
    let Some((_, after_bracket)) = rest.split_once("](") else {
        return false;
    };
    let Some((target, _)) = after_bracket.split_once(')') else {
        return false;
    };
    let target_clean = target
        .trim()
        .split('#')
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    target_clean.to_ascii_lowercase().ends_with(".md")
}

/// Load entries from `--from markdown` (single `.md` file or directory walk).
fn load_markdown(
    source: &Path,
    prefix: &str,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
    ignore_root: Option<&Path>,
) -> Result<(Vec<Candidate>, Vec<SkippedFile>), String> {
    if !source.exists() {
        return Err(format!("source path does not exist: {}", source.display()));
    }

    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut skipped: Vec<SkippedFile> = Vec::new();

    if source.is_file() {
        let rel = source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file.md")
            .to_string();
        files.push((source.to_path_buf(), rel));
    } else if source.is_dir() {
        walk_markdown_dir(source, source, 0, &mut files, &mut skipped)?;
        files.sort_by(|a, b| a.1.cmp(&b.1));
    } else {
        return Err(format!(
            "source path is neither a file nor a directory: {}",
            source.display()
        ));
    }

    let mut candidates = Vec::new();
    let mut used_keys: HashSet<String> = HashSet::new();

    for (abs_path, rel_slash) in files {
        if let Some(rule) =
            path_is_ignored(policy, ws_ignore, ignore_root, &abs_path.to_string_lossy())
        {
            skipped.push(SkippedFile {
                source_file: rel_slash,
                reason: format!("ignored by privacy policy ({rule})"),
            });
            continue;
        }
        let meta = std::fs::metadata(&abs_path)
            .map_err(|e| format!("stat {}: {e}", abs_path.display()))?;
        if meta.len() > MAX_MD_FILE_BYTES {
            skipped.push(SkippedFile {
                source_file: rel_slash,
                reason: format!("exceeds {} byte limit", MAX_MD_FILE_BYTES),
            });
            continue;
        }
        let raw = std::fs::read_to_string(&abs_path)
            .map_err(|e| format!("cannot read {}: {e}", abs_path.display()))?;
        let (fm, body) = parse_frontmatter(&raw);
        let rel_slug = slugify_relpath(&rel_slash);
        let base_key = format!("{prefix}.{rel_slug}");
        let memory_type = claude_type_to_memory_type(fm.claude_type.as_deref());

        let sections = split_h2_sections(body);
        if sections.is_empty() {
            skipped.push(SkippedFile {
                source_file: rel_slash,
                reason: "empty content".to_string(),
            });
            continue;
        }

        for (sec_slug, sec_text) in sections {
            if candidates.len() >= MAX_IMPORT_ENTRIES {
                skipped.push(SkippedFile {
                    source_file: rel_slash.clone(),
                    reason: format!("exceeds {MAX_IMPORT_ENTRIES} entry limit"),
                });
                break;
            }
            let (clean_text, mut redacted_count) =
                apply_import_text_policy(sec_text.trim(), policy)?;
            if clean_text.trim().is_empty() {
                continue;
            }
            let key_raw = match sec_slug {
                Some(s) => format!("{base_key}.{s}"),
                None => base_key.clone(),
            };
            let key = dedup_key(key_raw, &mut used_keys);
            let mut metadata = Map::new();
            metadata.insert(
                "imported_from".to_string(),
                Value::String("markdown".to_string()),
            );
            metadata.insert("source_file".to_string(), Value::String(rel_slash.clone()));
            if let Some(ct) = &fm.claude_type {
                let (clean_ct, n_ct) = apply_import_text_policy(ct.trim(), policy)?;
                redacted_count += n_ct;
                if !clean_ct.is_empty() {
                    metadata.insert("claude_type".to_string(), Value::String(clean_ct));
                }
            }
            candidates.push(Candidate {
                key,
                source_file: rel_slash.clone(),
                content: clean_text,
                memory_type,
                metadata,
                redacted_secrets: redacted_count,
            });
        }
    }

    Ok((candidates, skipped))
}

fn walk_markdown_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String)>,
    skipped: &mut Vec<SkippedFile>,
) -> Result<(), String> {
    if depth > MAX_WALK_DEPTH {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read directory {}: {e}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();

    for path in entries {
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if SKIPPED_DIRS.contains(&name) {
                continue;
            }
            walk_markdown_dir(root, &path, depth + 1, out, skipped)?;
        } else if meta.is_file() && is_markdown_file(&path) {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if out.len() >= MAX_MD_FILES {
                skipped.push(SkippedFile {
                    source_file: rel,
                    reason: format!("exceeds {MAX_MD_FILES} file limit"),
                });
                continue;
            }
            out.push((path, rel));
        }
    }
    Ok(())
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// Split a Markdown body on top-level `## ` H2 headings (outside fenced code
/// blocks) **only when more than 1 H2 section exists**. Returns `(Option<slug>, content)`.
pub(crate) fn split_h2_sections(body: &str) -> Vec<(Option<String>, String)> {
    let mut h2_lines: Vec<(usize, String)> = Vec::new();
    let lines: Vec<&str> = body.lines().collect();
    let mut in_fence: Option<char> = None;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(fence_ch) = in_fence {
            if trimmed.starts_with(&fence_ch.to_string().repeat(3)) {
                in_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            in_fence = Some('`');
            continue;
        }
        if trimmed.starts_with("~~~") {
            in_fence = Some('~');
            continue;
        }
        if let Some(heading) = line.strip_prefix("## ") {
            let title = heading.trim().trim_end_matches('#').trim();
            if !title.is_empty() {
                h2_lines.push((idx, title.to_string()));
            }
        }
    }

    if h2_lines.len() <= 1 {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        return vec![(None, trimmed.to_string())];
    }

    let mut out = Vec::new();
    // Optional preamble before the first H2: keep only if it has prose beyond H1/blank lines.
    let first_h2 = h2_lines[0].0;
    if first_h2 > 0 {
        let pre_slice = &lines[..first_h2];
        let has_pre_prose = pre_slice
            .iter()
            .map(|l| l.trim())
            .any(|t| !t.is_empty() && !is_markdown_heading(t));
        if has_pre_prose {
            let pre = pre_slice.join("\n").trim().to_string();
            if !pre.is_empty() {
                out.push((None, pre));
            }
        }
    }

    for i in 0..h2_lines.len() {
        let start = h2_lines[i].0;
        let end = h2_lines.get(i + 1).map_or(lines.len(), |&(next, _)| next);
        let section_text = lines[start..end].join("\n").trim().to_string();
        if !section_text.is_empty() {
            let slug = slugify_segment(&h2_lines[i].1);
            out.push((Some(slug), section_text));
        }
    }

    out
}

/// Convert a relative file path like `docs/api/auth_v2.md` to a deterministic
/// dot-separated slug (`docs.api.auth-v2`).
pub(crate) fn slugify_relpath(rel_slash: &str) -> String {
    let without_ext = rel_slash
        .strip_suffix(".md")
        .or_else(|| rel_slash.strip_suffix(".MD"))
        .or_else(|| rel_slash.strip_suffix(".markdown"))
        .or_else(|| rel_slash.strip_suffix(".MARKDOWN"))
        .unwrap_or(rel_slash);
    let parts: Vec<String> = without_ext
        .split('/')
        .map(slugify_segment)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        "file".to_string()
    } else {
        parts.join(".")
    }
}

/// Convert a filename stem or heading title into a lowercase `[a-z0-9-]` slug.
pub(crate) fn slugify_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_dash = false;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

fn dedup_key(base: String, used: &mut HashSet<String>) -> String {
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2.. {
        let cand = format!("{base}-{n}");
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_claude_project_dir_encodes_slashes_and_dots() {
        assert_eq!(
            encode_claude_project_dir(Path::new("/Users/x/mnemo.nosync")),
            "-Users-x-mnemo-nosync"
        );
        assert_eq!(
            encode_claude_project_dir(Path::new("/Users/x/mnemo.nosync/")),
            "-Users-x-mnemo-nosync"
        );
        assert_eq!(
            encode_claude_project_dir(Path::new("/home/dev/my_app.v2")),
            "-home-dev-my-app-v2"
        );
    }

    #[test]
    fn parse_frontmatter_handles_top_level_and_nested_metadata() {
        let top = "---\nname: Release branch\ndescription: Always branch first\ntype: feedback\n---\nNever tag main.\n";
        let (fm, body) = parse_frontmatter(top);
        assert_eq!(fm.name.as_deref(), Some("Release branch"));
        assert_eq!(fm.description.as_deref(), Some("Always branch first"));
        assert_eq!(fm.claude_type.as_deref(), Some("feedback"));
        assert_eq!(body.trim(), "Never tag main.");
        assert_eq!(
            claude_type_to_memory_type(fm.claude_type.as_deref()),
            MemoryType::Procedural
        );

        let nested = "---\nname: \"Sprint goal\"\nmetadata:\n  type: project\n  description: 'Q4 cut'\n---\nShip v0.23.0.\n";
        let (fm2, body2) = parse_frontmatter(nested);
        assert_eq!(fm2.name.as_deref(), Some("Sprint goal"));
        assert_eq!(fm2.description.as_deref(), Some("Q4 cut"));
        assert_eq!(fm2.claude_type.as_deref(), Some("project"));
        assert_eq!(body2.trim(), "Ship v0.23.0.");
        assert_eq!(
            claude_type_to_memory_type(fm2.claude_type.as_deref()),
            MemoryType::Episodic
        );
    }

    #[test]
    fn filter_memory_index_skips_pure_index_and_keeps_standalone_prose() {
        let pure_index = "# Memory\n\n## Feedback\n- [No mocks](feedback_no_mocks.md) — Use real DB\n* [Release](./release.md)\n";
        assert_eq!(filter_memory_index(pure_index), None);

        let mixed = "# Memory\n\nDeploy only on Tuesdays.\n\n- [No mocks](feedback_no_mocks.md) — Use real DB\n";
        let kept = filter_memory_index(mixed).unwrap();
        assert!(kept.contains("Deploy only on Tuesdays."));
        assert!(!kept.contains("feedback_no_mocks.md"));
    }

    #[test]
    fn split_h2_sections_splits_only_when_multiple_h2_and_respects_code_fences() {
        let single = "# Doc\n\n## Only Section\nHello world.\n";
        let s1 = split_h2_sections(single);
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].0, None);

        let multi = "# Doc\n\n## First Topic\nAlpha.\n```sh\n## not a heading\n```\n\n## Second Topic\nBeta.\n";
        let s2 = split_h2_sections(multi);
        assert_eq!(s2.len(), 2);
        assert_eq!(s2[0].0.as_deref(), Some("first-topic"));
        assert!(s2[0].1.contains("## not a heading"));
        assert_eq!(s2[1].0.as_deref(), Some("second-topic"));
        assert!(s2[1].1.contains("Beta."));
    }
}
