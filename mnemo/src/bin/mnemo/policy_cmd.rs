//! v0.28.0 (`spec.v0280` rev 2, `REV-034.2`, `REV-036.2`):
//! `mnemo policy show|set|add|remove|check|reset` — manage and inspect the
//! inside-brain `policy.privacy` record and workspace `.mnemoignore`.
//!
//! Security boundary:
//! - Strengthening (raising modes or adding ignore/protect/pattern rules)
//!   works non-interactively.
//! - Weakening (lowering any mode, removing any existing rule, or resetting a
//!   non-empty policy) ALWAYS requires an interactive TTY on stdin with an
//!   explicit confirmation prompt — NO `--yes`, `--force`, or env bypass exists.
//! - `check` NEVER echoes matched secret or PII text (class names only).

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use mnemo_engine::{
    path_is_ignored, path_is_protected, MnemoIgnore, PolicyMode, PolicyPreset, PrivacyPolicy,
};
use serde::Serialize;

use crate::inspect::Secret;
use crate::{detect_workspace_root, fmt, open_r, open_w, FlushNoting};

/// Output format for `mnemo policy show` and `mnemo policy check`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PolicyOutputFormat {
    Text,
    Json,
}

#[derive(Subcommand, Debug)]
pub enum PolicyCmd {
    /// Show the active inside-brain privacy policy and workspace `.mnemoignore`.
    Show {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value = "text")]
        format: PolicyOutputFormat,
    },
    /// Set enforcement modes or apply a built-in preset (`secrets-only`, `personal-finance`, `strict`).
    Set {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Built-in preset (`secrets-only`, `personal-finance`, `strict`).
        #[arg(long)]
        preset: Option<String>,
        /// Mode for the 8 built-in developer secret shapes (`off`, `redact`, `reject`).
        #[arg(long)]
        secrets: Option<String>,
        /// Mode for precision-first PII classes (`off`, `redact`, `reject`).
        #[arg(long)]
        pii: Option<String>,
        /// Mode for custom literal/glob patterns (`off`, `redact`, `reject`).
        #[arg(long = "custom-mode")]
        custom_mode: Option<String>,
    },
    /// Add ignore globs, `protect.read_only` globs, or custom literal/glob patterns.
    Add {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Path glob(s) to ignore across import, hooks, and `--ref` checks.
        #[arg(long = "ignore")]
        ignore: Vec<String>,
        /// Path glob(s) to hard-deny on file-mutation PreToolUse hooks.
        #[arg(long = "protect-read-only")]
        protect_read_only: Vec<String>,
        /// Custom literal/glob text pattern(s) (`*` / `?`, max 32 patterns, 256 B each).
        #[arg(long = "pattern")]
        patterns: Vec<String>,
        /// Optional enforcement mode for custom patterns (`off`, `redact`, `reject`).
        #[arg(long = "custom-mode")]
        custom_mode: Option<String>,
    },
    /// Remove ignore globs, `protect.read_only` globs, or custom patterns (requires interactive TTY).
    Remove {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Ignore glob(s) to remove.
        #[arg(long = "ignore")]
        ignore: Vec<String>,
        /// `protect.read_only` glob(s) to remove.
        #[arg(long = "protect-read-only")]
        protect_read_only: Vec<String>,
        /// Custom text pattern(s) to remove.
        #[arg(long = "pattern")]
        patterns: Vec<String>,
    },
    /// Dry-run text and/or a file path against the active policy (exit 0 clean, exit 2 matched).
    Check {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Text snippet to check against secrets, PII, and custom patterns.
        #[arg(long)]
        text: Option<String>,
        /// File path to check against ignore and `protect.read_only` globs.
        #[arg(long = "path")]
        check_path: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value = "text")]
        format: PolicyOutputFormat,
    },
    /// Reset the inside-brain privacy policy to default off/empty (requires interactive TTY if non-empty).
    Reset {
        /// Path to the `.mnemo` brain file (optional; auto-discovers project brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
    },
}

impl PolicyCmd {
    pub fn path_mut(&mut self) -> &mut String {
        match self {
            Self::Show { path, .. }
            | Self::Set { path, .. }
            | Self::Add { path, .. }
            | Self::Remove { path, .. }
            | Self::Check { path, .. }
            | Self::Reset { path } => path,
        }
    }

    pub fn brain_path(&self) -> &str {
        match self {
            Self::Show { path, .. }
            | Self::Set { path, .. }
            | Self::Add { path, .. }
            | Self::Remove { path, .. }
            | Self::Check { path, .. }
            | Self::Reset { path } => path.as_str(),
        }
    }
}

#[derive(Serialize)]
struct PolicyShowJson<'a> {
    brain: &'a str,
    policy: &'a PrivacyPolicy,
    merge_conflict: bool,
    workspace_root: Option<String>,
    workspace_mnemoignore_path: Option<String>,
    workspace_mnemoignore_rules: usize,
    guardrail_note: &'static str,
}

#[derive(Serialize)]
struct PolicyCheckJson {
    matched: bool,
    rejected_classes: Vec<&'static str>,
    redacted_classes: Vec<&'static str>,
    redacted_count: usize,
    ignored_by: Option<String>,
    protected_by: Option<String>,
}

const GUARDRAIL_NOTE: &str =
    "protect.read_only is enforced at the agent PreToolUse guardrail layer; use OS permissions (chmod 444 / chflags uchg) for kernel-level write protection.";

fn require_interactive_tty_confirm(action: &str) -> Result<(), String> {
    if !io::stdin().is_terminal() {
        return Err(format!(
            "refusing {action} from a non-interactive session: weakening, removing, or resetting \
             inside-brain privacy policy requires an interactive TTY"
        ));
    }
    eprint!("mnemo policy: {action}. Confirm? [y/N]: ");
    let _ = io::stderr().flush();
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("reading confirmation: {e}"))?;
    let ans = line.trim().to_ascii_lowercase();
    if ans == "y" || ans == "yes" {
        Ok(())
    } else {
        Err("aborted: privacy policy unchanged".into())
    }
}

fn workspace_ignore_info(root: Option<&Path>) -> (MnemoIgnore, Option<PathBuf>) {
    let Some(r) = root else {
        return (MnemoIgnore::default(), None);
    };
    let ignore_file = r.join(".mnemoignore");
    if ignore_file.is_file() {
        (MnemoIgnore::load_root(r), Some(ignore_file))
    } else {
        (MnemoIgnore::default(), None)
    }
}

/// Run `mnemo policy ...`. Returns process exit code (`0` clean/ok, `2` on
/// `policy check` match).
pub fn run(
    cmd: PolicyCmd,
    resolve_secret: impl FnOnce(&str) -> Result<Secret, String>,
) -> Result<i32, String> {
    let path = cmd.brain_path().to_string();
    let secret = resolve_secret(&path)?;
    let ws_root = detect_workspace_root();

    match cmd {
        PolicyCmd::Show { format, .. } => {
            let mut db = open_r(&path, &secret).map_err(fmt)?;
            let (policy, has_conflict) = db.privacy_policy_report().map_err(fmt)?;
            let (ws_ignore, ws_ignore_path) = workspace_ignore_info(ws_root.as_deref());
            match format {
                PolicyOutputFormat::Json => {
                    let payload = PolicyShowJson {
                        brain: &path,
                        policy: &policy,
                        merge_conflict: has_conflict,
                        workspace_root: ws_root.as_ref().map(|p| p.display().to_string()),
                        workspace_mnemoignore_path: ws_ignore_path
                            .as_ref()
                            .map(|p| p.display().to_string()),
                        workspace_mnemoignore_rules: ws_ignore.rules.len(),
                        guardrail_note: GUARDRAIL_NOTE,
                    };
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload)
                            .map_err(|e| format!("serializing policy: {e}"))?
                    );
                }
                PolicyOutputFormat::Text => {
                    println!("Privacy policy ({path}):");
                    if has_conflict {
                        println!(
                            "  WARNING: unresolved sync/merge conflict on policy.privacy (enforcing fail-closed strictest union until resolved with `mnemo policy set`)"
                        );
                    }
                    println!("  secrets:           {}", policy.secrets.as_str());
                    println!("  pii:               {}", policy.pii.as_str());
                    println!(
                        "  custom_patterns:   {} ({} pattern(s))",
                        policy.custom_mode.as_str(),
                        policy.custom_patterns.len()
                    );
                    for p in &policy.custom_patterns {
                        println!("    - {p}");
                    }
                    println!("  ignore:            {} rule(s)", policy.ignore.len());
                    for g in &policy.ignore {
                        println!("    - {g}");
                    }
                    println!(
                        "  protect.read_only: {} rule(s)",
                        policy.protect_read_only.len()
                    );
                    for g in &policy.protect_read_only {
                        println!("    - {g}");
                    }
                    if let Some(p) = ws_ignore_path {
                        println!(
                            "  workspace .mnemoignore: {} ({} rule(s); unioned with brain ignore, cannot weaken brain policy)",
                            p.display(),
                            ws_ignore.rules.len()
                        );
                    } else {
                        println!("  workspace .mnemoignore: none");
                    }
                    println!("  note: {GUARDRAIL_NOTE}");
                }
            }
            Ok(0)
        }
        PolicyCmd::Set {
            preset,
            secrets,
            pii,
            custom_mode,
            ..
        } => {
            if preset.is_none() && secrets.is_none() && pii.is_none() && custom_mode.is_none() {
                return Err(
                    "specify at least one of --preset, --secrets, --pii, or --custom-mode".into(),
                );
            }
            let mut db = open_w(&path, &secret, "policy set").map_err(fmt)?;
            let current = db.privacy_policy().map_err(fmt)?;
            let mut next = match preset.as_deref() {
                Some(p) => {
                    let base = PolicyPreset::parse(p).map_err(fmt)?.build();
                    // Keep existing custom patterns when applying a preset unless reset.
                    let mut merged = base;
                    merged.custom_patterns = current.custom_patterns.clone();
                    merged
                }
                None => current.clone(),
            };
            if let Some(s) = secrets.as_deref() {
                next.secrets = PolicyMode::parse(s).map_err(fmt)?;
            }
            if let Some(p) = pii.as_deref() {
                next.pii = PolicyMode::parse(p).map_err(fmt)?;
            }
            if let Some(c) = custom_mode.as_deref() {
                next.custom_mode = PolicyMode::parse(c).map_err(fmt)?;
            }
            let next = next.normalized_and_validated().map_err(fmt)?;
            if current.is_weakened_by(&next) {
                drop(db);
                require_interactive_tty_confirm("weakening inside-brain privacy policy")?;
                let mut db2 = open_w(&path, &secret, "policy set").map_err(fmt)?;
                db2.set_policy(next.clone()).map_err(fmt)?;
                db2.flush_noting()?;
            } else {
                db.set_policy(next.clone()).map_err(fmt)?;
                db.flush_noting()?;
            }
            println!(
                "updated privacy policy: secrets={}, pii={}, custom={} ({}), ignore={}, protect.read_only={}",
                next.secrets.as_str(),
                next.pii.as_str(),
                next.custom_mode.as_str(),
                next.custom_patterns.len(),
                next.ignore.len(),
                next.protect_read_only.len(),
            );
            Ok(0)
        }
        PolicyCmd::Add {
            ignore,
            protect_read_only,
            patterns,
            custom_mode,
            ..
        } => {
            if ignore.is_empty()
                && protect_read_only.is_empty()
                && patterns.is_empty()
                && custom_mode.is_none()
            {
                return Err(
                    "specify at least one of --ignore, --protect-read-only, or --pattern".into(),
                );
            }
            let mut db = open_w(&path, &secret, "policy add").map_err(fmt)?;
            let current = db.privacy_policy().map_err(fmt)?;
            let mut next = current.clone();
            next.ignore.extend(ignore);
            next.protect_read_only.extend(protect_read_only);
            let added_patterns = !patterns.is_empty();
            next.custom_patterns.extend(patterns);
            if let Some(c) = custom_mode.as_deref() {
                next.custom_mode = PolicyMode::parse(c).map_err(fmt)?;
            } else if added_patterns && next.custom_mode == PolicyMode::Off {
                next.custom_mode = PolicyMode::Reject;
            }
            let next = next.normalized_and_validated().map_err(fmt)?;
            if current.is_weakened_by(&next) {
                drop(db);
                require_interactive_tty_confirm("weakening inside-brain privacy policy")?;
                let mut db2 = open_w(&path, &secret, "policy add").map_err(fmt)?;
                db2.set_policy(next.clone()).map_err(fmt)?;
                db2.flush_noting()?;
            } else {
                db.set_policy(next.clone()).map_err(fmt)?;
                db.flush_noting()?;
            }
            println!(
                "updated privacy policy: secrets={}, pii={}, custom={} ({}), ignore={}, protect.read_only={}",
                next.secrets.as_str(),
                next.pii.as_str(),
                next.custom_mode.as_str(),
                next.custom_patterns.len(),
                next.ignore.len(),
                next.protect_read_only.len(),
            );
            Ok(0)
        }
        PolicyCmd::Remove {
            ignore,
            protect_read_only,
            patterns,
            ..
        } => {
            if ignore.is_empty() && protect_read_only.is_empty() && patterns.is_empty() {
                return Err(
                    "specify at least one of --ignore, --protect-read-only, or --pattern to remove"
                        .into(),
                );
            }
            let current = {
                let mut ro = open_r(&path, &secret).map_err(fmt)?;
                ro.privacy_policy().map_err(fmt)?
            };
            let mut next = current.clone();
            next.ignore
                .retain(|x| !ignore.iter().any(|r| r.trim() == x));
            next.protect_read_only
                .retain(|x| !protect_read_only.iter().any(|r| r.trim() == x));
            next.custom_patterns
                .retain(|x| !patterns.iter().any(|r| r.trim() == x));
            let next = next.normalized_and_validated().map_err(fmt)?;
            if current.is_weakened_by(&next) {
                require_interactive_tty_confirm("removing inside-brain privacy policy rule(s)")?;
            }
            let mut db = open_w(&path, &secret, "policy remove").map_err(fmt)?;
            db.set_policy(next.clone()).map_err(fmt)?;
            db.flush_noting()?;
            println!(
                "updated privacy policy: ignore={}, protect.read_only={}, custom_patterns={}",
                next.ignore.len(),
                next.protect_read_only.len(),
                next.custom_patterns.len(),
            );
            Ok(0)
        }
        PolicyCmd::Check {
            text,
            check_path,
            format,
            ..
        } => {
            if text.is_none() && check_path.is_none() {
                return Err("specify --text <TEXT> and/or --path <FILE>".into());
            }
            let mut db = open_r(&path, &secret).map_err(fmt)?;
            let policy = db.privacy_policy().map_err(fmt)?;
            let (ws_ignore, _) = workspace_ignore_info(ws_root.as_deref());

            let mut rejected_classes = Vec::new();
            let mut redacted_classes = Vec::new();
            let mut redacted_count = 0usize;
            if let Some(t) = text.as_deref() {
                let out = policy.evaluate_text(t);
                rejected_classes = out.rejected_classes;
                redacted_classes = out.redacted_classes;
                redacted_count = out.redacted_count;
            }
            let ignored_by = check_path
                .as_deref()
                .and_then(|p| path_is_ignored(&policy, &ws_ignore, ws_root.as_deref(), p));
            let protected_by = check_path
                .as_deref()
                .and_then(|p| path_is_protected(&policy.protect_read_only, ws_root.as_deref(), p));

            let matched = !rejected_classes.is_empty()
                || redacted_count > 0
                || ignored_by.is_some()
                || protected_by.is_some();

            match format {
                PolicyOutputFormat::Json => {
                    let payload = PolicyCheckJson {
                        matched,
                        rejected_classes,
                        redacted_classes,
                        redacted_count,
                        ignored_by,
                        protected_by,
                    };
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&payload)
                            .map_err(|e| format!("serializing check: {e}"))?
                    );
                }
                PolicyOutputFormat::Text => {
                    if !matched {
                        println!("clean: no privacy policy rules matched");
                    } else {
                        if !rejected_classes.is_empty() {
                            println!("rejected classes: {}", rejected_classes.join(", "));
                        }
                        if redacted_count > 0 {
                            println!(
                                "redacted classes: {} ({redacted_count} span(s))",
                                redacted_classes.join(", ")
                            );
                        }
                        if let Some(rule) = &ignored_by {
                            println!("ignored path: matched rule ({rule})");
                        }
                        if let Some(rule) = &protected_by {
                            println!("protect.read_only path: matched rule ({rule})");
                        }
                    }
                }
            }
            Ok(if matched { 2 } else { 0 })
        }
        PolicyCmd::Reset { .. } => {
            let current = {
                let mut ro = open_r(&path, &secret).map_err(fmt)?;
                ro.privacy_policy().map_err(fmt)?
            };
            if current.is_weakened_by(&PrivacyPolicy::default()) {
                require_interactive_tty_confirm(
                    "resetting inside-brain privacy policy to off/empty",
                )?;
            }
            let mut db = open_w(&path, &secret, "policy reset").map_err(fmt)?;
            db.clear_policy().map_err(fmt)?;
            db.flush_noting()?;
            println!("reset inside-brain privacy policy to default (off/empty)");
            Ok(0)
        }
    }
}
