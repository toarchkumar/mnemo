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
use std::process::Command;

use clap::ValueEnum;
use mnemo_engine::{
    is_caller_key, path_is_ignored, redact, Memory, MemoryType, MnemoIgnore, PolicyMode,
    PrivacyPolicy, WriteOutcome, MNEMO_META_CONFIRMED_AT, MNEMO_META_EPISTEMIC, MNEMO_META_NS,
    MNEMO_META_REFS,
};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::inspect::Secret;
use crate::{
    embed_first, fmt, memory_from_json, new_embedder, open_r, open_w, project, FlushNoting,
};

/// Default git commit scan cap for `mnemo import --from git` and `mnemo absorb`.
pub(crate) const DEFAULT_GIT_LIMIT: usize = 200;
/// Default git history lookback window in days.
pub(crate) const DEFAULT_GIT_SINCE_DAYS: u64 = 90;
/// Default cap on staged items for `mnemo import --from git` and `mnemo absorb`.
pub(crate) const DEFAULT_MAX_ITEMS: usize = 35;
/// Commits touching more than this many files suppress `file:<path>` refs to
/// avoid monorepo / bulk-churn ref spam.
const BULK_CHURN_FILE_LIMIT: usize = 20;
/// Maximum `file:<path>` refs attached to a single mined commit.
const MAX_REFS_PER_COMMIT: usize = 5;
/// Minimum cleaned non-trailer body character count to qualify as a multi-line
/// rationale commit.
const MIN_RATIONALE_BODY_CHARS: usize = 60;
/// Maximum character length kept per mined git commit content.
const MAX_GIT_CONTENT_CHARS: usize = 2000;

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
    ".mnemo",
    ".mnemo.nosync",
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
    /// Local git history (reverts and high-signal rationale commits staged as `[Hypothesis]`).
    Git,
}

impl ImportFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jsonl => "jsonl",
            Self::ClaudeMemory => "claude-memory",
            Self::Markdown => "markdown",
            Self::Git => "git",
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
    pub limit: usize,
    pub since_days: u64,
    pub max_items: usize,
    pub embed_cmd: Option<String>,
    pub embed_name: Option<String>,
    pub embed_normalize: bool,
    pub embed_query: Option<String>,
    pub embed_timeout: u64,
    pub secret: Secret,
    pub moved: bool,
}

/// All options for `mnemo absorb`.
pub struct AbsorbOpts {
    pub path: String,
    pub dry_run: bool,
    pub limit: usize,
    pub since_days: u64,
    pub max_items: usize,
    pub no_git: bool,
    pub no_docs: bool,
    pub no_claude: bool,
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

/// Per-source counts for `mnemo absorb` and `mnemo onboard` bootstrap previews.
#[derive(Clone, Debug, Default, Serialize)]
pub struct AbsorbSourceCounts {
    pub git_reverts: usize,
    pub git_decisions: usize,
    pub adr_notes: usize,
    pub claude_notes: usize,
    pub scanned_commits: usize,
}

impl AbsorbSourceCounts {
    pub fn total(&self) -> usize {
        self.git_reverts + self.git_decisions + self.adr_notes + self.claude_notes
    }
}

/// Read-only Day-1 bootstrap preview used by `mnemo onboard`.
#[derive(Clone, Debug, Default)]
pub(crate) struct BootstrapPreview {
    pub counts: AbsorbSourceCounts,
    pub shallow_note: Option<String>,
}

/// Outcome returned when `mnemo onboard` runs Day-1 bootstrap.
#[derive(Clone, Debug, Default)]
pub(crate) struct BootstrapOutcome {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub redacted_secrets: usize,
    /// `(existing_rel_path, sample_key)` for `Try it now: mnemo why <file>`.
    pub try_it_now: Option<(String, String)>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shallow_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<AbsorbSourceCounts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub try_it_now: Option<String>,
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
        ImportFrom::ClaudeMemory | ImportFrom::Markdown | ImportFrom::Git => run_structured(opts),
    }
}

/// Determine the workspace root for root-only `.mnemoignore` resolution during
/// `mnemo import`. Resolves Git toplevel or non-git workspace root (`.mnemo`,
/// `.mnemo.nosync`, or `~/.mnemo/workspaces.json` binding) via
/// `project::workspace_root`, falling back to the source directory.
fn import_ignore_root(source: &Path) -> Option<PathBuf> {
    let abs = if source.is_absolute() {
        source.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(source)
    };
    let dir = if abs.is_dir() {
        abs
    } else {
        abs.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())?
    };
    Some(project::workspace_root(&dir))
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
                    shallow_note: None,
                    sources: None,
                    try_it_now: None,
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
                shallow_note: None,
                sources: None,
                try_it_now: None,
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

/// Keyed, redacted, idempotent import for `--from claude-memory`, `--from markdown`,
/// and `--from git`.
fn run_structured(opts: Opts) -> Result<(), String> {
    let default_prefix = match opts.from {
        ImportFrom::ClaudeMemory => "import.claude",
        ImportFrom::Markdown => "import.md",
        ImportFrom::Git => "",
        ImportFrom::Jsonl => unreachable!(),
    };
    let custom_prefix = match opts.prefix.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim().trim_matches('.');
            if trimmed.is_empty() {
                return Err("--prefix must not be empty".into());
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    let prefix = custom_prefix
        .clone()
        .unwrap_or_else(|| default_prefix.to_string());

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
        ImportFrom::Git => resolve_git_repo_root(opts.file.as_deref(), opts.moved)?,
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

    let (candidates, skipped_files, shallow_note, source_counts) = match opts.from {
        ImportFrom::ClaudeMemory => {
            let (c, s) = load_claude_memory(
                &source_path,
                &prefix,
                &policy,
                &ws_ignore,
                ignore_root.as_deref(),
            )?;
            (c, s, None, None)
        }
        ImportFrom::Markdown => {
            let (c, s) = load_markdown(
                &source_path,
                &prefix,
                &policy,
                &ws_ignore,
                ignore_root.as_deref(),
            )?;
            (c, s, None, None)
        }
        ImportFrom::Git => {
            let mined = load_git_history(
                &source_path,
                custom_prefix.as_deref(),
                opts.limit,
                opts.since_days,
                opts.max_items,
                &policy,
                &ws_ignore,
            )?;
            let counts = AbsorbSourceCounts {
                git_reverts: mined.reverts,
                git_decisions: mined.decisions,
                adr_notes: 0,
                claude_notes: 0,
                scanned_commits: mined.scanned_commits,
            };
            (
                mined
                    .candidates
                    .into_iter()
                    .map(|rc| rc.candidate)
                    .collect(),
                mined.skipped,
                mined.shallow_note,
                Some(counts),
            )
        }
        ImportFrom::Jsonl => unreachable!(),
    };

    let exec = ExecOpts {
        brain_path: &opts.path,
        secret: &opts.secret,
        from_label: opts.from.as_str(),
        source_label: &source_path.display().to_string(),
        dry_run: opts.dry_run,
        agent: opts.agent.as_deref(),
        embed_cmd: opts.embed_cmd.as_deref(),
        embed_name: opts.embed_name.as_deref(),
        embed_normalize: opts.embed_normalize,
        embed_query: opts.embed_query.as_deref(),
        embed_timeout: opts.embed_timeout,
        workspace_root: ignore_root.as_deref(),
        try_it_now_root: (opts.from == ImportFrom::Git).then_some(source_path.as_path()),
        shallow_note,
        sources: source_counts,
    };
    let report = execute_candidates(exec, &candidates, &skipped_files)?;
    print_report(&report, opts.format)?;
    Ok(())
}

struct ExecOpts<'a> {
    brain_path: &'a str,
    secret: &'a Secret,
    from_label: &'a str,
    source_label: &'a str,
    dry_run: bool,
    agent: Option<&'a str>,
    embed_cmd: Option<&'a str>,
    embed_name: Option<&'a str>,
    embed_normalize: bool,
    embed_query: Option<&'a str>,
    embed_timeout: u64,
    workspace_root: Option<&'a Path>,
    try_it_now_root: Option<&'a Path>,
    shallow_note: Option<String>,
    sources: Option<AbsorbSourceCounts>,
}

/// Shared two-phase, single-batch-embed, single-WAL-flush executor for
/// `import --from claude-memory|markdown|git`, `absorb`, and `onboard` bootstrap.
fn execute_candidates(
    opts: ExecOpts<'_>,
    candidates: &[Candidate],
    skipped_files: &[SkippedFile],
) -> Result<ImportReport, String> {
    // Phase 1: strictly read-only pre-check to resolve default agent and classify
    // each candidate as Add / Update / Unchanged without mutating the brain or
    // starting the embedder.
    let (agent, plans, existing_ids) = {
        let mut ro = open_r(opts.brain_path, opts.secret).map_err(fmt)?;
        let dims = ro.dimensions();
        let agent = match opts.agent {
            Some(a) => Some(a.to_string()),
            None => ro.default_agent().map_err(fmt)?,
        };
        let mut plans = Vec::with_capacity(candidates.len());
        let mut existing_ids = Vec::with_capacity(candidates.len());
        for cand in candidates {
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
                    // Never demote a user-confirmed [Fact] back down to [Hypothesis]
                    // on a repeated git import or absorb run.
                    let incoming_is_hypothesis = probe
                        .metadata
                        .get(MNEMO_META_EPISTEMIC)
                        .and_then(Value::as_str)
                        == Some("hypothesis");
                    let live_is_confirmed = prev.metadata.contains_key(MNEMO_META_CONFIRMED_AT);
                    if (incoming_is_hypothesis && live_is_confirmed)
                        || same_user_fields(&probe, &prev)
                    {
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

    let try_it_now_pair = opts
        .try_it_now_root
        .and_then(|root| pick_best_existing_file_ref(root, candidates));

    let mut report = ImportReport {
        from: opts.from_label.to_string(),
        source: opts.source_label.to_string(),
        brain: opts.brain_path.to_string(),
        dry_run: opts.dry_run,
        added: 0,
        updated: 0,
        unchanged: 0,
        skipped: skipped_files.len(),
        redacted_secrets: candidates.iter().map(|c| c.redacted_secrets).sum(),
        shallow_note: opts.shallow_note,
        sources: opts.sources,
        try_it_now: None,
        items: Vec::with_capacity(candidates.len() + skipped_files.len()),
    };

    for sf in skipped_files {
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
        if !opts.dry_run && (report.added + report.updated + report.unchanged) > 0 {
            if let Some((file, key)) = try_it_now_pair {
                report.try_it_now = Some(format_try_it_now(&file, &key));
            }
        }
        return Ok(report);
    }

    // Phase 2: embed only the candidates that need to be added or updated, while
    // unlocked (12.4 slow work first).
    let texts: Vec<&str> = to_write_indices
        .iter()
        .map(|&i| candidates[i].content.as_str())
        .collect();
    let query = opts.embed_query.unwrap_or_default();
    let (mut db, vectors) = match embed_first(
        opts.brain_path,
        opts.embed_cmd,
        opts.embed_name,
        opts.embed_normalize,
        opts.embed_timeout,
        query,
        &texts,
    )? {
        Some((embedder, vectors)) => {
            let mut db = open_w(opts.brain_path, opts.secret, opts.from_label).map_err(fmt)?;
            db.set_embedder(embedder).map_err(fmt)?;
            (db, vectors)
        }
        None => {
            let mut db = open_w(opts.brain_path, opts.secret, opts.from_label).map_err(fmt)?;
            let embedder = new_embedder(
                opts.embed_cmd,
                opts.embed_name,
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

    if let Some(root) = opts.workspace_root {
        db.set_workspace_root(Some(root.to_path_buf()));
    }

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

    if let Some((file, key)) = try_it_now_pair {
        if report.added + report.updated + report.unchanged > 0 {
            report.try_it_now = Some(format_try_it_now(&file, &key));
        }
    }

    Ok(report)
}

/// Format the Day-1 proof line for `absorb`, `import --from git`, and `onboard`
/// (plain text, zero Markdown backticks).
pub(crate) fn format_try_it_now(existing_file: &str, sample_key: &str) -> String {
    format!(
        "Try it now: mnemo why {existing_file}  (staged as [Hypothesis] -- confirm keepers with \
         mnemo confirm {sample_key} or mnemo inspect)"
    )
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
            if report.from == "absorb" {
                println!(
                    "{prefix}absorb ({}): added {}, updated {}, unchanged {}, skipped {}, redacted_secrets {} (staged as [Hypothesis])",
                    report.source,
                    report.added,
                    report.updated,
                    report.unchanged,
                    report.skipped,
                    report.redacted_secrets
                );
                if let Some(src) = &report.sources {
                    println!(
                        "  sources: {} git revert(s), {} git decision(s), {} ADR note(s), {} Claude memory note(s) (scanned {} commit(s))",
                        src.git_reverts,
                        src.git_decisions,
                        src.adr_notes,
                        src.claude_notes,
                        src.scanned_commits
                    );
                }
            } else {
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
            }
            if let Some(note) = &report.shallow_note {
                println!("  note: {note}");
            }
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
            if let Some(try_line) = &report.try_it_now {
                println!("{try_line}");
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
/// (including caller-owned `_mnemo.*` keys such as `_mnemo.refs` and `_mnemo.epistemic`).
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
            .filter(|(k, _)| !k.starts_with(MNEMO_META_NS) || is_caller_key(k))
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

/// Worktree-aware discovery of `~/.claude/projects/<encoded>/memory`
/// directories for `root` and (in linked worktrees) the main worktree root
/// derived from `<git-common-dir>/..`.
///
/// Returned directories are deduplicated by canonical path and guaranteed to
/// exist as directories.
pub(crate) fn discover_claude_memory_dirs(
    home: &Path,
    root: &Path,
    common_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let projects_root = home.join(".claude").join("projects");
    let mut candidate_roots: Vec<PathBuf> = Vec::with_capacity(4);
    let mut push_root = |p: PathBuf| {
        if let Ok(canon) = std::fs::canonicalize(&p) {
            let cp = project::plain(canon);
            if !candidate_roots.contains(&cp) {
                candidate_roots.push(cp);
            }
        }
        let plain = project::plain(p);
        if !candidate_roots.contains(&plain) {
            candidate_roots.push(plain);
        }
    };

    push_root(root.to_path_buf());

    // In a linked Git worktree, `<git-common-dir>` is `<main-repo>/.git`, so
    // `<git-common-dir>/..` is the main worktree root where Claude auto-memory
    // often lives (`REV-042.1`).
    let owned_common;
    let common = match common_dir {
        Some(c) => Some(c),
        None => {
            owned_common = project::common_dir(root).ok();
            owned_common.as_deref()
        }
    };
    if let Some(cd) = common {
        if let Some(main_root) = cd.parent().filter(|p| !p.as_os_str().is_empty()) {
            push_root(main_root.to_path_buf());
        }
    }

    let mut dirs = Vec::new();
    let mut seen_canon: HashSet<PathBuf> = HashSet::new();
    for r in &candidate_roots {
        let dir = projects_root
            .join(encode_claude_project_dir(r))
            .join("memory");
        if !dir.is_dir() {
            continue;
        }
        let key = std::fs::canonicalize(&dir)
            .map(project::plain)
            .unwrap_or_else(|_| dir.clone());
        if seen_canon.insert(key) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Count non-symlink Markdown files in worktree-aware
/// `~/.claude/projects/<encoded>/memory` directories for `root` (read-only
/// metadata, `<1ms`).
pub(crate) fn count_claude_memory_notes(home: &Path, root: &Path) -> usize {
    let mut total = 0usize;
    for dir in discover_claude_memory_dirs(home, root, None) {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        total += rd
            .flatten()
            .filter(|e| {
                let path = e.path();
                std::fs::symlink_metadata(&path)
                    .map(|m| !m.file_type().is_symlink() && m.is_file())
                    .unwrap_or(false)
                    && is_markdown_file(&path)
            })
            .count();
    }
    total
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

/// Auto-discover `~/.claude/projects/<encoded>/memory` for the current repo /
/// worktree (falling back to `<git-common-dir>/..` in linked worktrees).
fn discover_claude_memory_dir(moved: bool) -> Result<PathBuf, String> {
    let home = user_home_dir()?;
    let (start, _) = project::start_dir(moved)?;
    let top = project::toplevel(&start).ok();
    let common = project::common_dir(&start).ok();
    let primary_root = top.as_deref().unwrap_or(&start);

    let dirs = discover_claude_memory_dirs(&home, primary_root, common.as_deref());
    if let Some(first) = dirs.into_iter().next() {
        return Ok(first);
    }
    if top.is_some() {
        let start_dirs = discover_claude_memory_dirs(&home, &start, common.as_deref());
        if let Some(first) = start_dirs.into_iter().next() {
            return Ok(first);
        }
    }

    let projects_root = home.join(".claude").join("projects");
    let primary = projects_root
        .join(encode_claude_project_dir(primary_root))
        .join("memory");
    Err(format!(
        "no Claude Code memory directory found at {}; pass an explicit path to \
         `mnemo import --from claude-memory [PATH] <DIR>`",
        primary.display()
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

    for (raw_path, rel_slash) in files {
        let abs_path = if raw_path.is_absolute() {
            raw_path
        } else {
            std::env::current_dir()
                .map(|d| d.join(&raw_path))
                .unwrap_or(raw_path)
        };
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

// --- Local git history miner, repo ADR discovery, and `mnemo absorb` -----------------

struct GitMineResult {
    candidates: Vec<RankedCandidate>,
    skipped: Vec<SkippedFile>,
    shallow_note: Option<String>,
    scanned_commits: usize,
    reverts: usize,
    decisions: usize,
}

#[derive(Debug)]
struct RankedCandidate {
    /// Cross-source / git priority tier (lower = higher priority):
    /// 1 = git revert (`dead_end.git.*`)
    /// 2 = repo ADR or `Mnemo-Ref:` / ADR / security / breaking git decision
    /// 3 = Claude auto-memory note
    /// 4 = general multi-line git rationale commit
    tier: u8,
    has_mnemo_ref: bool,
    has_strong_signal: bool,
    signal_len: usize,
    order_idx: usize,
    source_kind: AbsorbKind,
    candidate: Candidate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbsorbKind {
    GitRevert,
    GitDecision,
    AdrNote,
    ClaudeNote,
}

#[derive(Debug)]
struct GitFileChange {
    status: String,
    path: String,
}

/// Resolve the git repository toplevel for `--from git` or `absorb`.
fn resolve_git_repo_root(explicit: Option<&str>, moved: bool) -> Result<PathBuf, String> {
    let start = match explicit {
        Some(p) => {
            let pb = PathBuf::from(p);
            if !pb.exists() {
                return Err(format!("source path does not exist: {}", pb.display()));
            }
            if pb.is_file() {
                pb.parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or(pb)
            } else {
                pb
            }
        }
        None => project::start_dir(moved)?.0,
    };
    project::toplevel(&start).map_err(|e| format!("git repository not found: {e}"))
}

fn git_has_head(repo_root: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(repo_root)
        .stdin(std::process::Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git_is_shallow(repo_root: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-shallow-repository"])
        .current_dir(repo_root)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
}

fn is_git_trailer_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "signed-off-by:",
        "co-authored-by:",
        "reviewed-by:",
        "acked-by:",
        "tested-by:",
        "reported-by:",
        "suggested-by:",
        "change-id:",
        "cherry-picked-from:",
        "mnemo-ref:",
        "git-svn-id:",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    // "(cherry picked from commit ...)" boilerplate
    lower.starts_with("(cherry picked from commit ")
}

fn extract_mnemo_refs_from_body(body: &str) -> Vec<String> {
    let mut refs = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("mnemo-ref:") {
            let orig_rest = &trimmed[trimmed.len() - rest.len()..];
            for tok in orig_rest.split(|c: char| c == ',' || c.is_whitespace()) {
                let r = tok.trim();
                if !r.is_empty() && !refs.iter().any(|x| x == r) {
                    refs.push(r.to_string());
                }
            }
        }
    }
    refs
}

fn clean_commit_body(body: &str, is_merge: bool) -> String {
    let mut lines = Vec::new();
    let mut in_conflicts = false;
    for raw in body.lines() {
        let trimmed = raw.trim();
        if is_merge {
            if trimmed.starts_with("# Conflicts:") || trimmed.starts_with("Conflicts:") {
                in_conflicts = true;
                continue;
            }
            if in_conflicts {
                if trimmed.is_empty() {
                    in_conflicts = false;
                }
                continue;
            }
            if trimmed.starts_with("Merge pull request #")
                || trimmed.starts_with("Merge branch ")
                || trimmed.starts_with("Merge remote-tracking branch ")
                || trimmed.starts_with("Merge tag ")
                || trimmed.starts_with('#')
            {
                continue;
            }
        }
        if is_git_trailer_line(trimmed) {
            continue;
        }
        lines.push(raw.trim_end());
    }
    lines.join("\n").trim().to_string()
}

fn is_revert_subject(subject: &str) -> bool {
    let t = subject.trim();
    let lower = t.to_ascii_lowercase();
    lower.starts_with("revert \"")
        || lower.starts_with("revert '")
        || lower.starts_with("revert:")
        || lower.starts_with("revert(")
        || (lower.starts_with("revert ") && lower.contains("commit "))
}

fn is_reformat_subject(subject: &str) -> bool {
    let lower = subject.trim().to_ascii_lowercase();
    for kw in [
        "rustfmt",
        "cargo fmt",
        "gofmt",
        "prettier",
        "reformat",
        "format all",
        "auto-format",
        "autoformat",
        "mass rename",
        "bulk rename",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    lower.starts_with("fmt:")
        || lower.starts_with("style:")
        || lower.starts_with("format:")
        || lower == "fmt"
        || lower == "format"
}

fn is_automated_bump_subject(subject: &str) -> bool {
    let lower = subject.trim().to_ascii_lowercase();
    lower.starts_with("bump ")
        || lower.starts_with("build(deps")
        || lower.starts_with("chore(deps")
        || lower.starts_with("deps:")
        || lower.starts_with("deps(")
        || lower.contains("dependabot")
        || lower.contains("renovate[bot]")
        || lower.starts_with("update dependency ")
        || lower.starts_with("update dependencies")
}

fn is_noisy_one_liner_subject(subject: &str) -> bool {
    let lower = subject.trim().to_ascii_lowercase();
    if is_reformat_subject(&lower) || is_automated_bump_subject(&lower) {
        return true;
    }
    for prefix in [
        "chore:",
        "chore(",
        "ci:",
        "ci(",
        "lint:",
        "lint(",
        "typo:",
        "fix typo",
        "fix typos",
        "typos",
        "wip",
        "fixup!",
        "squash!",
        "release v",
        "prepare release",
        "clippy",
        "eslint",
        "ruff",
    ] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    // Pure version-bump subjects like "v0.29.2" or "0.29.2"
    let stripped = lower.strip_prefix('v').unwrap_or(&lower);
    !stripped.is_empty()
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
}

fn has_strong_decision_signal(subject: &str, body: &str) -> bool {
    let combined = format!(
        "{}\n{}",
        subject.to_ascii_lowercase(),
        body.to_ascii_lowercase()
    );
    for kw in [
        "adr",
        "architecture",
        "invariant",
        "breaking change",
        "breaking:",
        "security",
        "cve-",
        "migration",
        "migrate ",
        "deprecate",
        "rationale",
        "tradeoff",
        "trade-off",
        "root cause",
        "workaround",
        "decision:",
    ] {
        if combined.contains(kw) {
            return true;
        }
    }
    false
}

fn subject_has_explicit_decision_keyword(subject: &str) -> bool {
    let lower = subject.to_ascii_lowercase();
    for kw in [
        "adr",
        "architecture",
        "breaking change",
        "breaking:",
        "security:",
        "cve-",
        "migrate ",
        "migration",
        "deprecate ",
    ] {
        if lower.contains(kw) {
            return true;
        }
    }
    false
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn parse_name_status_lines(raw: &str) -> Vec<GitFileChange> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let status = parts[0].trim();
        if status.is_empty() {
            continue;
        }
        // For rename/copy (`R100\told\tnew`), use the destination path (`parts[2]`).
        let path = if (status.starts_with('R') || status.starts_with('C')) && parts.len() >= 3 {
            parts[2].trim()
        } else {
            parts[1].trim()
        };
        if !path.is_empty() {
            out.push(GitFileChange {
                status: status.to_string(),
                path: path.replace('\\', "/"),
            });
        }
    }
    out
}

/// Validate an extra `Mnemo-Ref:` trailer ref before attaching it to a mined
/// commit candidate (`RB-030.2`). Drops any ref that:
/// - fails or mutates under `apply_import_text_policy` (secrets / PII / custom),
/// - extracts as a file path (`file:`-prefixed OR bare path-like via the engine's
///   canonical `extract_ref_path_for_policy`) that escapes `repo_root` (`..`,
///   absolute path, or Windows drive prefix), or
/// - matches `union(policy.ignore, workspace .mnemoignore)` via `path_is_ignored`.
fn sanitize_extra_mnemo_ref(
    raw: &str,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
    repo_root: &Path,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match apply_import_text_policy(trimmed, policy) {
        Ok((clean, redacted)) if redacted == 0 && clean == trimmed => {}
        _ => return None,
    }
    if let Some(path_part) = mnemo_engine::extract_ref_path_for_policy(trimmed) {
        let normalized = path_part.replace('\\', "/");
        if normalized.starts_with('/')
            || normalized.split('/').any(|seg| seg == "..")
            || Path::new(path_part).is_absolute()
            || Path::new(path_part).components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return None;
        }
        if path_is_ignored(policy, ws_ignore, Some(repo_root), path_part).is_some() {
            return None;
        }
    }
    Some(trimmed.to_string())
}

/// Mine local git history for reverts (`dead_end.git.<short-sha>`) and
/// high-signal rationale commits (`decision.git.<short-sha>`), all staged as
/// `[Hypothesis]`.
fn load_git_history(
    repo_root: &Path,
    custom_prefix: Option<&str>,
    limit: usize,
    since_days: u64,
    max_items: usize,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
) -> Result<GitMineResult, String> {
    if !git_has_head(repo_root) {
        return Ok(GitMineResult {
            candidates: Vec::new(),
            skipped: Vec::new(),
            shallow_note: None,
            scanned_commits: 0,
            reverts: 0,
            decisions: 0,
        });
    }

    let is_shallow = git_is_shallow(repo_root);
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotepath=false", "log", "--no-color"]);
    if limit > 0 {
        cmd.arg(format!("-n{limit}"));
    }
    if since_days > 0 {
        cmd.arg(format!("--since={since_days} days ago"));
    }
    cmd.args([
        "--name-status",
        "--format=%x1e%H%x1f%h%x1f%P%x1f%cI%x1f%s%x1f%b%x1f",
    ]);
    cmd.current_dir(repo_root)
        .stdin(std::process::Stdio::null());

    let out = cmd
        .output()
        .map_err(|e| format!("failed to run git log in {}: {e}", repo_root.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("does not have any commits yet") || out.status.code() == Some(128) {
            return Ok(GitMineResult {
                candidates: Vec::new(),
                skipped: Vec::new(),
                shallow_note: is_shallow
                    .then(|| "shallow clone: scanned 0 available commit(s)".to_string()),
                scanned_commits: 0,
                reverts: 0,
                decisions: 0,
            });
        }
        return Err(format!("git log failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut ranked: Vec<RankedCandidate> = Vec::new();
    let mut skipped: Vec<SkippedFile> = Vec::new();
    let mut scanned_commits = 0usize;

    for (order_idx, raw_rec) in stdout.split('\x1e').skip(1).enumerate() {
        let fields: Vec<&str> = raw_rec.splitn(7, '\x1f').collect();
        if fields.len() < 6 {
            continue;
        }
        scanned_commits += 1;

        let full_sha = fields[0].trim();
        let short_sha_raw = fields[1].trim();
        let short_sha = if short_sha_raw.is_empty() {
            &full_sha[..7.min(full_sha.len())]
        } else {
            short_sha_raw
        };
        if short_sha.is_empty() {
            continue;
        }
        let parents: Vec<&str> = fields[2].split_whitespace().collect();
        let is_merge = parents.len() > 1;
        let date_iso = fields[3].trim();
        let date_short = date_iso.get(..10).unwrap_or(date_iso);
        let subject = fields[4].trim();
        let raw_body = fields[5];
        let name_status_raw = fields.get(6).copied().unwrap_or("");

        if subject.is_empty() {
            continue;
        }

        let files = parse_name_status_lines(name_status_raw);
        let total_files = files.len();
        let all_renames = !files.is_empty() && files.iter().all(|f| f.status.starts_with('R'));

        // Filter touched files through union(policy.ignore, .mnemoignore).
        // Only attach `file:<path>` refs for paths that still exist on disk at
        // HEAD so Day-1 staged hypotheses are not immediately flagged
        // `[Stale | drifted]` because an earlier commit also deleted a file.
        let mut allowed_existing: Vec<String> = Vec::new();
        let mut ignored_files = 0usize;
        for f in &files {
            if path_is_ignored(policy, ws_ignore, Some(repo_root), &f.path).is_some() {
                ignored_files += 1;
                continue;
            }
            if !f.status.starts_with('D')
                && repo_root.join(&f.path).is_file()
                && !allowed_existing.contains(&f.path)
            {
                allowed_existing.push(f.path.clone());
            }
        }
        if total_files > 0 && ignored_files == total_files {
            skipped.push(SkippedFile {
                source_file: format!("git:{short_sha}"),
                reason: "all touched paths excluded by .mnemoignore / privacy policy".into(),
            });
            continue;
        }

        let mnemo_refs = extract_mnemo_refs_from_body(raw_body);
        let has_mnemo_ref = !mnemo_refs.is_empty();
        let clean_body = clean_commit_body(raw_body, is_merge);
        let clean_body_chars = clean_body.chars().count();
        let is_revert = is_revert_subject(subject);

        // Filter out noisy commits and bare merges without custom rationale.
        if !is_revert {
            if !has_mnemo_ref && is_automated_bump_subject(subject) {
                continue;
            }
            if is_merge && !has_mnemo_ref && clean_body_chars < MIN_RATIONALE_BODY_CHARS {
                continue;
            }
            if !has_mnemo_ref
                && clean_body_chars < MIN_RATIONALE_BODY_CHARS
                && is_noisy_one_liner_subject(subject)
            {
                continue;
            }
        }

        let strong_signal = has_strong_decision_signal(subject, &clean_body);
        let (tier, source_kind, memory_type, key, git_kind) = if is_revert {
            let k = match custom_prefix {
                Some(p) => format!("{p}.dead_end.{short_sha}"),
                None => format!("dead_end.git.{short_sha}"),
            };
            (
                1u8,
                AbsorbKind::GitRevert,
                MemoryType::Episodic,
                k,
                "revert",
            )
        } else {
            let qualifies = has_mnemo_ref
                || clean_body_chars >= MIN_RATIONALE_BODY_CHARS
                || (subject_has_explicit_decision_keyword(subject)
                    && (subject.chars().count() + clean_body_chars) >= 40);
            if !qualifies {
                continue;
            }
            let tier = if has_mnemo_ref || strong_signal {
                2u8
            } else {
                4u8
            };
            let k = match custom_prefix {
                Some(p) => format!("{p}.decision.{short_sha}"),
                None => format!("decision.git.{short_sha}"),
            };
            (
                tier,
                AbsorbKind::GitDecision,
                MemoryType::Semantic,
                k,
                "decision",
            )
        };

        let raw_content = if clean_body.is_empty() {
            format!("Git {git_kind} ({short_sha}, {date_short}): {subject}")
        } else {
            format!("Git {git_kind} ({short_sha}, {date_short}): {subject}\n\n{clean_body}")
        };
        let raw_content = truncate_chars(&raw_content, MAX_GIT_CONTENT_CHARS);

        // Enforce inside-brain privacy policy + secret redaction. In `Reject`
        // mode, skip the offending commit with a class-name-only reason (never
        // echoing secret text) rather than crashing the whole bootstrap pass.
        let (content, redacted_secrets) = match apply_import_text_policy(&raw_content, policy) {
            Ok(pair) => pair,
            Err(reason) => {
                skipped.push(SkippedFile {
                    source_file: format!("git:{short_sha}"),
                    reason,
                });
                continue;
            }
        };

        // Monorepo / bulk-churn ref guard (`REV-042.1`): commits touching >20
        // files or pure rename/reformat commits attach ZERO `file:<path>` refs
        // so unrelated files are never spammed in `mnemo why`.
        let suppress_file_refs =
            total_files > BULK_CHURN_FILE_LIMIT || all_renames || is_reformat_subject(subject);

        let mut refs: Vec<String> = vec![format!("git:{short_sha}")];
        if !suppress_file_refs {
            for p in allowed_existing.iter().take(MAX_REFS_PER_COMMIT) {
                let r = format!("file:{p}");
                if !refs.contains(&r) {
                    refs.push(r);
                }
            }
        }
        for extra in mnemo_refs {
            if let Some(clean_ref) = sanitize_extra_mnemo_ref(&extra, policy, ws_ignore, repo_root)
            {
                if !refs.contains(&clean_ref) {
                    refs.push(clean_ref);
                }
            }
        }

        let mut metadata = Map::new();
        metadata.insert("imported_from".into(), Value::String("git".into()));
        metadata.insert("git_commit".into(), Value::String(short_sha.to_string()));
        metadata.insert("git_date".into(), Value::String(date_short.to_string()));
        metadata.insert("git_kind".into(), Value::String(git_kind.into()));
        metadata.insert(
            MNEMO_META_EPISTEMIC.into(),
            Value::String("hypothesis".into()),
        );
        metadata.insert(
            MNEMO_META_REFS.into(),
            Value::Array(refs.into_iter().map(Value::String).collect()),
        );

        ranked.push(RankedCandidate {
            tier,
            has_mnemo_ref,
            has_strong_signal: strong_signal,
            signal_len: clean_body_chars,
            order_idx,
            source_kind,
            candidate: Candidate {
                key,
                source_file: format!("git:{short_sha}"),
                content,
                memory_type,
                metadata,
                redacted_secrets,
            },
        });
    }

    sort_and_cap_ranked(&mut ranked, max_items);

    let mut reverts = 0usize;
    let mut decisions = 0usize;
    for rc in &ranked {
        match rc.source_kind {
            AbsorbKind::GitRevert => reverts += 1,
            AbsorbKind::GitDecision => decisions += 1,
            _ => {}
        }
    }

    let shallow_note =
        is_shallow.then(|| format!("shallow clone: scanned {scanned_commits} available commit(s)"));

    Ok(GitMineResult {
        candidates: ranked,
        skipped,
        shallow_note,
        scanned_commits,
        reverts,
        decisions,
    })
}

fn sort_and_cap_ranked(ranked: &mut Vec<RankedCandidate>, max_items: usize) {
    ranked.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.has_mnemo_ref.cmp(&a.has_mnemo_ref))
            .then_with(|| b.has_strong_signal.cmp(&a.has_strong_signal))
            .then_with(|| b.signal_len.cmp(&a.signal_len))
            .then_with(|| a.order_idx.cmp(&b.order_idx))
            .then_with(|| a.candidate.key.cmp(&b.candidate.key))
    });
    if ranked.len() > max_items {
        ranked.truncate(max_items);
    }
}

/// Auto-discover repository ADRs (`docs/adr/`, `ADR/`, `DECISIONS.md`) under
/// `repo_root`, staging every entry as `[Hypothesis]` with `file:<rel>` ref.
fn load_repo_adrs(
    repo_root: &Path,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
) -> (Vec<Candidate>, Vec<SkippedFile>) {
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    let mut md_files: Vec<PathBuf> = Vec::new();

    // 1. ADR directories: `docs/adr`, `ADR`, `adr` (deduplicated by canonical path).
    for rel_dir in ["docs/adr", "ADR", "adr"] {
        let dir = repo_root.join(rel_dir);
        if !dir.is_dir() {
            continue;
        }
        if std::fs::symlink_metadata(&dir)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut dir_files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                std::fs::symlink_metadata(p)
                    .map(|m| !m.file_type().is_symlink() && m.is_file())
                    .unwrap_or(false)
                    && is_markdown_file(p)
            })
            .collect();
        dir_files.sort();
        for p in dir_files {
            let canon = std::fs::canonicalize(&p)
                .map(project::plain)
                .unwrap_or_else(|_| p.clone());
            if seen_files.insert(canon) {
                md_files.push(p);
            }
        }
    }

    // 2. Root-level `DECISIONS.md` / `decisions.md`.
    for rel_file in ["DECISIONS.md", "decisions.md"] {
        let p = repo_root.join(rel_file);
        if std::fs::symlink_metadata(&p)
            .map(|m| !m.file_type().is_symlink() && m.is_file())
            .unwrap_or(false)
        {
            let canon = std::fs::canonicalize(&p)
                .map(project::plain)
                .unwrap_or_else(|_| p.clone());
            if seen_files.insert(canon) {
                md_files.push(p);
            }
        }
    }

    for path in md_files {
        let rel = path
            .strip_prefix(repo_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        if let Some(rule) = path_is_ignored(policy, ws_ignore, Some(repo_root), &rel) {
            skipped.push(SkippedFile {
                source_file: rel,
                reason: format!("ignored by privacy policy / .mnemoignore ({rule})"),
            });
            continue;
        }

        match load_markdown(&path, "import.adr", policy, ws_ignore, Some(repo_root)) {
            Ok((file_cands, file_skips)) => {
                for mut c in file_cands {
                    c.key = dedup_key(c.key, &mut seen_keys);
                    c.source_file = rel.clone();
                    c.metadata
                        .insert("imported_from".into(), Value::String("adr".into()));
                    c.metadata
                        .insert("source_file".into(), Value::String(rel.clone()));
                    c.metadata.insert(
                        MNEMO_META_EPISTEMIC.into(),
                        Value::String("hypothesis".into()),
                    );
                    c.metadata.insert(
                        MNEMO_META_REFS.into(),
                        Value::Array(vec![Value::String(format!("file:{rel}"))]),
                    );
                    candidates.push(c);
                }
                skipped.extend(file_skips);
            }
            Err(reason) => {
                skipped.push(SkippedFile {
                    source_file: rel,
                    reason,
                });
            }
        }
    }

    (candidates, skipped)
}

/// Load Claude auto-memory notes from all worktree-aware directories for
/// `absorb`, staging every entry as `[Hypothesis]` and skipping policy-rejected
/// files cleanly instead of aborting the whole bootstrap pass.
fn load_claude_memory_for_absorb(
    home: &Path,
    repo_root: &Path,
    common_dir: Option<&Path>,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
) -> (Vec<Candidate>, Vec<SkippedFile>) {
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for dir in discover_claude_memory_dirs(home, repo_root, common_dir) {
        match load_claude_memory(&dir, "import.claude", policy, ws_ignore, Some(repo_root)) {
            Ok((cands, skips)) => {
                for mut c in cands {
                    if seen_keys.insert(c.key.clone()) {
                        c.metadata.insert(
                            MNEMO_META_EPISTEMIC.into(),
                            Value::String("hypothesis".into()),
                        );
                        candidates.push(c);
                    }
                }
                skipped.extend(skips);
            }
            Err(reason) => {
                skipped.push(SkippedFile {
                    source_file: dir.display().to_string(),
                    reason,
                });
            }
        }
    }

    (candidates, skipped)
}

/// Pick the most-referenced `file:<rel>` across `candidates` whose path
/// **currently exists on disk at `repo_root`**, paired with a sample key
/// referencing it (`REV-042.1` — never suggests a deleted file).
fn pick_best_existing_file_ref(
    repo_root: &Path,
    candidates: &[Candidate],
) -> Option<(String, String)> {
    // Map existing rel path -> (ref_count, first_seen_idx, sample_key)
    let mut counts: BTreeMap<String, (usize, usize, String)> = BTreeMap::new();
    for (idx, cand) in candidates.iter().enumerate() {
        let Some(arr) = cand.metadata.get(MNEMO_META_REFS).and_then(Value::as_array) else {
            continue;
        };
        let mut seen_in_cand: HashSet<&str> = HashSet::new();
        for v in arr {
            let Some(raw) = v.as_str() else {
                continue;
            };
            let Some(rel) = raw.strip_prefix("file:") else {
                continue;
            };
            if rel.is_empty()
                || rel.starts_with('/')
                || rel.starts_with('\\')
                || rel.contains("..")
                || !seen_in_cand.insert(rel)
            {
                continue;
            }
            if !repo_root.join(rel).is_file() {
                continue;
            }
            counts
                .entry(rel.to_string())
                .and_modify(|e| e.0 += 1)
                .or_insert_with(|| (1, idx, cand.key.clone()));
        }
    }

    counts
        .into_iter()
        .max_by(|(p_a, (c_a, idx_a, _)), (p_b, (c_b, idx_b, _))| {
            c_a.cmp(c_b)
                .then_with(|| idx_b.cmp(idx_a))
                .then_with(|| p_b.cmp(p_a))
        })
        .map(|(rel, (_, _, key))| (rel, key))
}

struct CollectedAbsorb {
    candidates: Vec<Candidate>,
    skipped: Vec<SkippedFile>,
    counts: AbsorbSourceCounts,
    shallow_note: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn collect_absorb_sources(
    repo_root: &Path,
    common_dir: Option<&Path>,
    home: Option<&Path>,
    limit: usize,
    since_days: u64,
    max_items: usize,
    no_git: bool,
    no_docs: bool,
    no_claude: bool,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
) -> Result<CollectedAbsorb, String> {
    let mut ranked: Vec<RankedCandidate> = Vec::new();
    let mut skipped: Vec<SkippedFile> = Vec::new();
    let mut shallow_note: Option<String> = None;
    let mut scanned_commits = 0usize;
    let mut order_seq = 0usize;

    if !no_git && common_dir.is_some() {
        let mined = load_git_history(
            repo_root, None, limit, since_days, max_items, policy, ws_ignore,
        )?;
        shallow_note = mined.shallow_note;
        scanned_commits = mined.scanned_commits;
        skipped.extend(mined.skipped);
        // RB-030.2: preserve the original `RankedCandidate` metadata (`tier`,
        // `has_mnemo_ref`, `has_strong_signal`, `signal_len`, `source_kind`)
        // from `load_git_history` so `Mnemo-Ref:` commits remain Tier 2 even
        // after `clean_commit_body` strips trailer lines from `cand.content`.
        for mut rc in mined.candidates {
            rc.order_idx = order_seq;
            order_seq += 1;
            ranked.push(rc);
        }
    }

    if !no_docs {
        let (adr_cands, adr_skips) = load_repo_adrs(repo_root, policy, ws_ignore);
        skipped.extend(adr_skips);
        for cand in adr_cands {
            let signal_len = cand.content.chars().count();
            ranked.push(RankedCandidate {
                tier: 2u8,
                has_mnemo_ref: false,
                has_strong_signal: true,
                signal_len,
                order_idx: order_seq,
                source_kind: AbsorbKind::AdrNote,
                candidate: cand,
            });
            order_seq += 1;
        }
    }

    if !no_claude {
        if let Some(h) = home {
            let (cl_cands, cl_skips) =
                load_claude_memory_for_absorb(h, repo_root, common_dir, policy, ws_ignore);
            skipped.extend(cl_skips);
            for cand in cl_cands {
                let signal_len = cand.content.chars().count();
                ranked.push(RankedCandidate {
                    tier: 3u8,
                    has_mnemo_ref: false,
                    has_strong_signal: false,
                    signal_len,
                    order_idx: order_seq,
                    source_kind: AbsorbKind::ClaudeNote,
                    candidate: cand,
                });
                order_seq += 1;
            }
        }
    }

    sort_and_cap_ranked(&mut ranked, max_items);

    let mut counts = AbsorbSourceCounts {
        scanned_commits,
        ..Default::default()
    };
    let mut candidates = Vec::with_capacity(ranked.len());
    for rc in ranked {
        match rc.source_kind {
            AbsorbKind::GitRevert => counts.git_reverts += 1,
            AbsorbKind::GitDecision => counts.git_decisions += 1,
            AbsorbKind::AdrNote => counts.adr_notes += 1,
            AbsorbKind::ClaudeNote => counts.claude_notes += 1,
        }
        candidates.push(rc.candidate);
    }

    Ok(CollectedAbsorb {
        candidates,
        skipped,
        counts,
        shallow_note,
    })
}

/// Entry point for top-level `mnemo absorb`.
pub fn run_absorb(opts: AbsorbOpts) -> Result<(), String> {
    if let Some(a) = &opts.agent {
        if !mnemo_engine::valid_agent_id(a) {
            return Err(format!(
                "--agent {a:?}: 1 to 64 of letters, digits, '.', '_' and '-'"
            ));
        }
    }

    let (start, _) = project::start_dir(opts.moved)?;
    let repo_root = project::workspace_root(&start);
    let common_dir = project::common_dir(&repo_root).ok();
    let home = user_home_dir().ok();

    let (policy, ws_ignore) = {
        let mut ro = open_r(&opts.path, &opts.secret).map_err(fmt)?;
        let pol = ro.privacy_policy().map_err(fmt)?;
        let ws = MnemoIgnore::load_root(&repo_root);
        (pol, ws)
    };

    let collected = collect_absorb_sources(
        &repo_root,
        common_dir.as_deref(),
        home.as_deref(),
        opts.limit,
        opts.since_days,
        opts.max_items,
        opts.no_git,
        opts.no_docs,
        opts.no_claude,
        &policy,
        &ws_ignore,
    )?;

    let exec = ExecOpts {
        brain_path: &opts.path,
        secret: &opts.secret,
        from_label: "absorb",
        source_label: &repo_root.display().to_string(),
        dry_run: opts.dry_run,
        agent: opts.agent.as_deref(),
        embed_cmd: opts.embed_cmd.as_deref(),
        embed_name: opts.embed_name.as_deref(),
        embed_normalize: opts.embed_normalize,
        embed_query: opts.embed_query.as_deref(),
        embed_timeout: opts.embed_timeout,
        workspace_root: Some(&repo_root),
        try_it_now_root: Some(&repo_root),
        shallow_note: collected.shallow_note,
        sources: Some(collected.counts),
    };
    let report = execute_candidates(exec, &collected.candidates, &collected.skipped)?;
    print_report(&report, opts.format)?;
    Ok(())
}

/// Fast, strictly read-only Day-1 bootstrap preview for `mnemo onboard`.
/// Never initializes an embedder and never mutates the brain.
pub(crate) fn preview_absorb_for_onboard(
    repo_root: &Path,
    common_dir: Option<&Path>,
    home: &Path,
    existing_brain: Option<&Path>,
) -> BootstrapPreview {
    let policy = existing_brain
        .and_then(|b| {
            let p = b.display().to_string();
            let secret = crate::secret_for(&p, &None, &None).ok()?;
            let mut ro = open_r(&p, &secret).ok()?;
            ro.privacy_policy().ok()
        })
        .unwrap_or_default();
    let ws_ignore = MnemoIgnore::load_root(repo_root);

    match collect_absorb_sources(
        repo_root,
        common_dir,
        Some(home),
        DEFAULT_GIT_LIMIT,
        DEFAULT_GIT_SINCE_DAYS,
        DEFAULT_MAX_ITEMS,
        false,
        false,
        false,
        &policy,
        &ws_ignore,
    ) {
        Ok(collected) => BootstrapPreview {
            counts: collected.counts,
            shallow_note: collected.shallow_note,
        },
        Err(_) => BootstrapPreview::default(),
    }
}

/// Execute Day-1 bootstrap during `mnemo onboard` using one batch embed + one
/// WAL flush, returning counts and the verified existing-file `Try it now` pair.
pub(crate) fn run_absorb_for_onboard(
    brain: &Path,
    repo_root: &Path,
    common_dir: Option<&Path>,
    home: &Path,
    embed_cmd: Option<&str>,
    embed_name: Option<&str>,
) -> Result<BootstrapOutcome, String> {
    let brain_str = brain.display().to_string();
    let secret = crate::secret_for(&brain_str, &None, &None)?;

    let (policy, ws_ignore) = {
        let mut ro = open_r(&brain_str, &secret).map_err(fmt)?;
        let pol = ro.privacy_policy().map_err(fmt)?;
        let ws = MnemoIgnore::load_root(repo_root);
        (pol, ws)
    };

    let collected = collect_absorb_sources(
        repo_root,
        common_dir,
        Some(home),
        DEFAULT_GIT_LIMIT,
        DEFAULT_GIT_SINCE_DAYS,
        DEFAULT_MAX_ITEMS,
        false,
        false,
        false,
        &policy,
        &ws_ignore,
    )?;

    let try_it_now_pair = pick_best_existing_file_ref(repo_root, &collected.candidates);

    let exec = ExecOpts {
        brain_path: &brain_str,
        secret: &secret,
        from_label: "absorb",
        source_label: &repo_root.display().to_string(),
        dry_run: false,
        agent: None,
        embed_cmd,
        embed_name,
        embed_normalize: true,
        embed_query: None,
        embed_timeout: 30,
        workspace_root: Some(repo_root),
        try_it_now_root: Some(repo_root),
        shallow_note: collected.shallow_note,
        sources: Some(collected.counts),
    };

    let report = execute_candidates(exec, &collected.candidates, &collected.skipped)?;
    let try_it_now = if report.added + report.updated + report.unchanged > 0 {
        try_it_now_pair
    } else {
        None
    };

    Ok(BootstrapOutcome {
        added: report.added,
        updated: report.updated,
        unchanged: report.unchanged,
        redacted_secrets: report.redacted_secrets,
        try_it_now,
    })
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

    #[test]
    fn git_miner_helpers_parse_trailers_reverts_noise_and_name_status() {
        assert!(is_revert_subject("Revert \"Enable async WAL\""));
        assert!(is_revert_subject("revert: roll back cache"));
        assert!(!is_revert_subject("Add retry backoff"));

        assert!(is_noisy_one_liner_subject("Bump serde from 1.0 to 1.1"));
        assert!(is_noisy_one_liner_subject("chore: fmt"));
        assert!(is_noisy_one_liner_subject("fix typo"));
        assert!(is_noisy_one_liner_subject("v0.29.2"));
        assert!(!is_noisy_one_liner_subject(
            "Use Argon2id for local key derivation"
        ));

        let body = "Chosen to resist offline cracking.\n\nMnemo-Ref: file:src/keys.rs, pr:42\nSigned-off-by: Dev <dev@example.com>\n";
        assert_eq!(
            extract_mnemo_refs_from_body(body),
            vec!["file:src/keys.rs".to_string(), "pr:42".to_string()]
        );
        assert_eq!(
            clean_commit_body(body, false),
            "Chosen to resist offline cracking."
        );

        let ns = "M\tsrc/a.rs\nR100\tsrc/old.rs\tsrc/new.rs\nD\tsrc/gone.rs\n";
        let parsed = parse_name_status_lines(ns);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].path, "src/a.rs");
        assert_eq!(parsed[1].status, "R100");
        assert_eq!(parsed[1].path, "src/new.rs");
        assert_eq!(parsed[2].status, "D");
    }
}
