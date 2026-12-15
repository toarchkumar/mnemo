//! v0.30.0 PR 2 (`v0300-2`, `REV-041.3`, `REV-042.2`): deterministic,
//! zero-API-key auto-staging of negative memory (`dead_end.*`) and explicit
//! user rules/corrections (`lesson.*`) inside existing lifecycle hooks.
//!
//! Invariants:
//! - Strictly staged as `Epistemic::Hypothesis` (NEVER auto-promoted to `[Fact]`).
//! - Never demotes an already-confirmed `[Fact]` (`_mnemo.confirmed_at`).
//! - Hard cap of 5 distinct auto-staged keys per session (deduped by normalized
//!   slug so repeats never burn the cap).
//! - Fast `<0.2ms` pure-string check on non-matching user prompts (zero brain
//!   open, zero embedder).
//! - Never downloads a model; uses cached-only `hook::embedder`.
//! - Every candidate passes through `redact::secrets`, active `PrivacyPolicy`,
//!   and `.mnemoignore` before writing.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use mnemo_engine::{
    path_is_ignored, redact, MemoryType, MnemoIgnore, PolicyMode, PrivacyPolicy, ThreadTurn,
};
use serde_json::Value;
use sha2::Digest;

use super::hook::Client;

/// Hard per-session cap on distinct auto-staged `lesson.*` / `dead_end.*` keys.
pub const MAX_AUTO_STAGE_PER_SESSION: usize = 5;

const MIN_LESSON_CHARS: usize = 15;
const MAX_LESSON_CHARS: usize = 240;
const MAX_REFS_PER_ITEM: usize = 5;
const MIN_DEAD_END_FAILURES: usize = 3;

/// Check whether `MNEMO_AUTO_STAGE` explicitly disables auto-staging
/// (`off` / `0` / `false` / `no`, case-insensitive).
pub fn env_auto_stage_disabled() -> bool {
    std::env::var("MNEMO_AUTO_STAGE").is_ok_and(|v| {
        let t = v.trim();
        t.eq_ignore_ascii_case("off")
            || t == "0"
            || t.eq_ignore_ascii_case("false")
            || t.eq_ignore_ascii_case("no")
    })
}

/// Candidate memory produced by the deterministic `lesson.*` or `dead_end.*`
/// detectors, ready for privacy filtering, deduplication, and `[Hypothesis]`
/// staging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoStageCandidate {
    pub key: String,
    /// Unnormalized seed text used to derive `key` (`normalized_key(kind, seed)`),
    /// kept so `sanitize_candidate_with_policy` recomputes `key` strictly AFTER
    /// built-in secret redaction AND active `PrivacyPolicy` (`Redact` mode)
    /// PII/custom redaction (`RB-030.1`).
    pub key_seed: String,
    pub content: String,
    pub memory_type: MemoryType,
    pub refs: Vec<String>,
    /// Repo-relative paths mentioned in the prompt/tool call BEFORE `.mnemoignore`
    /// filtering; if non-empty and ALL are ignored, the candidate is dropped.
    pub raw_mentioned_files: Vec<String>,
    pub kind: &'static str,
}

/// Lightweight in-memory tool event extracted directly from raw transcript
/// JSONL lines (never persisted verbatim to the brain).
#[derive(Clone, Debug)]
pub struct TranscriptToolEvent {
    pub turn_id: String,
    pub kind: ToolEventKind,
}

#[derive(Clone, Debug)]
pub enum ToolEventKind {
    ShellCall {
        call_id: Option<String>,
        command: String,
    },
    FileEdit {
        path: String,
    },
    ToolResult {
        call_id: Option<String>,
        is_error: bool,
        exit_nonzero: bool,
        exit_zero: bool,
    },
}

// --- Deterministic normalized slug -------------------------------------------------

/// Compute a deterministic normalized key (`<prefix>.<slug>`), truncating long
/// slugs with an 8-hex SHA-256 suffix so identical rules always deduplicate to
/// the exact same key without collisions.
pub fn normalized_key(prefix: &str, text: &str) -> String {
    let trimmed = text
        .trim()
        .trim_end_matches(['.', '!', ';', ',', ' ', '\t']);
    let lower = trimmed.to_ascii_lowercase();
    let mut slug = String::with_capacity(lower.len().min(64));
    let mut prev_dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        slug = "item".to_string();
    }
    if slug.len() > 48 {
        let h = sha2::Sha256::digest(lower.as_bytes());
        let hex: String = h[..4].iter().map(|b| format!("{b:02x}")).collect();
        let mut head: String = slug.chars().take(39).collect();
        while head.ends_with('-') {
            head.pop();
        }
        if head.is_empty() {
            slug = hex;
        } else {
            slug = format!("{head}-{hex}");
        }
    }
    format!("{prefix}.{slug}")
}

// --- High-precision `lesson.<slug>` detector (`REV-042.2`) -------------------------

const LESSON_TRIGGERS: &[&str] = &[
    "never use ",
    "always use ",
    "do not touch ",
    "don't touch ",
    "dont touch ",
    "do not use ",
    "don't use ",
    "dont use ",
    "do not edit ",
    "don't edit ",
    "dont edit ",
    "do not modify ",
    "don't modify ",
    "dont modify ",
    "stop suggesting ",
    "stop using ",
    "remember that ",
    "remember: ",
];

const REJECTED_PREFACES: &[&str] = &[
    "if ",
    "when ",
    "whenever ",
    "what if",
    "could you ",
    "can you ",
    "would you ",
    "will you ",
    "should we ",
    "should i ",
    "suppose ",
    "assuming ",
    "imagine ",
    "maybe ",
    "perhaps ",
    "what about ",
    "how about ",
    "why not ",
];

const PRONOUN_OR_FILLER: &[&str] = &[
    "it",
    "this",
    "that",
    "them",
    "those",
    "these",
    "here",
    "there",
    "anything",
    "something",
    "everything",
    "stuff",
    "things",
    "thing",
    "again",
    "anymore",
    "ever",
    "please",
    "now",
    "yet",
    "just",
    "really",
    "all",
    "for",
    "me",
    "us",
    "we",
    "you",
    "they",
    "him",
    "her",
    "the",
    "and",
    "but",
    "not",
    "with",
    "from",
    "into",
    "onto",
    "about",
    "over",
    "under",
    "also",
    "too",
    "very",
    "much",
    "more",
    "less",
    "some",
    "any",
    "one",
    "ones",
    "way",
    "instead",
    "of",
    "in",
    "on",
    "at",
    "to",
    "be",
    "is",
    "are",
    "was",
    "were",
    "been",
    "have",
    "has",
    "had",
    "do",
    "does",
    "did",
    "use",
    "using",
    "touch",
    "edit",
    "modify",
    "suggest",
    "suggesting",
    "remember",
    "never",
    "always",
];

fn looks_like_numbered_list(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i > 0
        && i + 1 < bytes.len()
        && matches!(bytes[i], b'.' | b')')
        && bytes[i + 1].is_ascii_whitespace()
}

fn contains_stack_trace_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("stack backtrace:")
        || lower.contains("traceback (most recent call last)")
        || lower.contains("panicked at ")
        || lower.contains("exception in thread")
        || lower.contains("goroutine ")
        || text.lines().any(|l| l.starts_with("    at "))
}

fn has_concrete_target(after_trigger: &str) -> bool {
    // 1. Any backticked code/identifier span (`foo`, `src/a.rs`) is concrete.
    let mut rest = after_trigger;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let inner = after[..end].trim();
        if inner.len() >= 2
            && !PRONOUN_OR_FILLER
                .iter()
                .any(|w| w.eq_ignore_ascii_case(inner))
        {
            return true;
        }
        rest = &after[end + 1..];
    }

    // 2. Any path/identifier or concrete non-stopword word (>= 3 chars).
    for raw in after_trigger.split_whitespace() {
        let tok = raw.trim_matches([
            '"', '\'', '`', '(', ')', '[', ']', '{', '}', ',', ';', ':', '!', '.',
        ]);
        if tok.is_empty() {
            continue;
        }
        // Path or identifier with separator (`/`, `.`, `_`, `-`) or `()` call syntax.
        if (tok.contains('/') || tok.contains('.') || tok.contains('_') || tok.contains('-'))
            && tok.chars().any(|c| c.is_ascii_alphanumeric())
            && tok.len() >= 3
        {
            return true;
        }
        let lower = tok.to_ascii_lowercase();
        if lower.len() >= 3
            && lower.chars().any(|c| c.is_ascii_alphabetic())
            && !PRONOUN_OR_FILLER.contains(&lower.as_str())
        {
            return true;
        }
    }
    false
}

/// Match a single explicit persistent user rule/correction from USER prompt or
/// USER turn text (`REV-042.2`). Fast `<0.2ms` pure string matching on
/// non-matches with zero allocations.
pub fn detect_lesson_from_user_text(
    text: &str,
    turn_id: Option<&str>,
    repo_root: Option<&Path>,
) -> Option<AutoStageCandidate> {
    let trimmed = text.trim();
    if trimmed.len() < MIN_LESSON_CHARS {
        return None;
    }
    // Whole-prompt structural rejection guards (`REV-042.2`).
    if trimmed.contains("```")
        || trimmed.contains("~~~")
        || trimmed.contains("http://")
        || trimmed.contains("https://")
        || trimmed.contains("[tool_result ")
        || trimmed.contains("[tool_use ")
        || contains_stack_trace_marker(trimmed)
    {
        return None;
    }
    let non_empty_lines: Vec<&str> = trimmed
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if non_empty_lines.is_empty() || non_empty_lines.len() > 3 {
        return None;
    }

    let mut matched_rule: Option<String> = None;
    for line in &non_empty_lines {
        // Reject blockquotes, bullet lists, numbered lists, and questions.
        if line.starts_with('>')
            || line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line.starts_with("• ")
            || looks_like_numbered_list(line)
            || line.contains('?')
        {
            continue;
        }

        let lower = line.to_ascii_lowercase();
        // Reject conditional or interrogative prefaces.
        if REJECTED_PREFACES.iter().any(|p| lower.starts_with(p)) {
            continue;
        }

        // Allow optional short correction lead-in (`"no, "` / `"please "`) at
        // line start, then require a closed-allowlist trigger phrase.
        let (candidate_slice, candidate_lower) = if let Some(rest) = lower.strip_prefix("no, ") {
            (&line[line.len() - rest.len()..], rest)
        } else if let Some(rest) = lower.strip_prefix("please ") {
            (&line[line.len() - rest.len()..], rest)
        } else {
            (*line, lower.as_str())
        };

        let mut found_trigger: Option<&str> = None;
        for &trig in LESSON_TRIGGERS {
            if candidate_lower.starts_with(trig) {
                found_trigger = Some(trig);
                break;
            }
        }
        let Some(trig) = found_trigger else {
            continue;
        };

        let rule = candidate_slice.trim();
        let char_len = rule.chars().count();
        if !(MIN_LESSON_CHARS..=MAX_LESSON_CHARS).contains(&char_len) {
            continue;
        }

        let after_trigger = &rule[trig.len()..];
        if !has_concrete_target(after_trigger) {
            continue;
        }

        matched_rule = Some(rule.to_string());
        break;
    }

    let rule = matched_rule?;
    // RB-030.1: redact secrets BEFORE deriving `normalized_key` so raw/mutated
    // secret substrings never enter `_mnemo.key`, sidecar notes, or exports.
    let redacted_rule = redact::secrets(&rule).text;
    let key = normalized_key("lesson", &redacted_rule);

    let raw_mentioned_files = extract_candidate_repo_paths(trimmed, repo_root);
    let mut refs: Vec<String> = Vec::new();
    if let Some(tid) = turn_id.filter(|s| !s.is_empty()) {
        refs.push(format!("turn:{tid}"));
    }
    if let Some(root) = repo_root {
        for rel in &raw_mentioned_files {
            if root.join(rel).is_file() {
                let r = format!("file:{rel}");
                if !refs.contains(&r) {
                    refs.push(r);
                    if refs.iter().filter(|x| x.starts_with("file:")).count() >= MAX_REFS_PER_ITEM {
                        break;
                    }
                }
            }
        }
    }

    Some(AutoStageCandidate {
        key,
        key_seed: rule.clone(),
        content: rule,
        memory_type: MemoryType::Procedural,
        refs,
        raw_mentioned_files,
        kind: "lesson",
    })
}

/// Extract candidate repo-relative file paths from prompt or command text.
fn extract_candidate_repo_paths(text: &str, repo_root: Option<&Path>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches([
            '`', '"', '\'', '(', ')', '[', ']', '{', '}', ',', ';', ':', '!', '?',
        ]);
        let tok = tok.trim_end_matches('.');
        if tok.is_empty() || tok.contains("://") || tok.starts_with('-') {
            continue;
        }
        let looks_like_path = tok.contains('/')
            || tok.contains('\\')
            || (tok.contains('.')
                && !tok.starts_with('.')
                && tok.rsplit('.').next().is_some_and(|ext| {
                    (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric())
                }));
        if !looks_like_path {
            continue;
        }
        if let Some(norm) = normalize_path_to_repo_rel(tok, repo_root) {
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn normalize_path_to_repo_rel(raw: &str, repo_root: Option<&Path>) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['"', '\'']);
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    let rel = if p.is_absolute() {
        let root = repo_root?;
        if let Ok(r) = p.strip_prefix(root) {
            r.to_string_lossy().replace('\\', "/")
        } else {
            let cp = std::fs::canonicalize(p).ok()?;
            let cr = std::fs::canonicalize(root).ok()?;
            cp.strip_prefix(&cr)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/")
        }
    } else {
        trimmed
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string()
    };
    if rel.is_empty() || rel.starts_with('/') || rel.split('/').any(|s| s == "..") {
        return None;
    }
    Some(rel)
}

// --- Raw JSONL tool-event extraction for `dead_end.*` ------------------------------

fn is_shell_tool_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    matches!(
        l.as_str(),
        "bash"
            | "shell"
            | "run_command"
            | "execute"
            | "exec"
            | "terminal"
            | "run_terminal_cmd"
            | "command"
            | "sh"
    ) || l.contains("bash")
        || l.contains("shell")
        || l.contains("command")
}

fn is_file_edit_tool_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    matches!(
        l.as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "strreplace"
            | "apply_patch"
            | "edit_file"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    )
}

fn extract_string_field<'a>(
    obj: &'a serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<&'a str> {
    for &k in keys {
        if let Some(s) = obj.get(k).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    None
}

fn result_text_exit_signals(text: &str) -> (bool, bool) {
    let lower = text.to_ascii_lowercase();
    let exit_zero = lower.contains("command exited with code 0")
        || lower.contains("exit code 0")
        || lower.contains("exited with 0")
        || (lower.contains("test result: ok") && !lower.contains("test result: failed"));
    let exit_nonzero = lower.contains("test result: failed")
        || lower.contains("command exited with code ")
            && !lower.contains("command exited with code 0")
        || lower.contains("exit code: 1")
        || lower.contains("exit code 1")
        || lower.contains("exit status 1")
        || lower.contains("error[e")
        || lower.contains("failed (")
        || lower.contains("assertion failed")
        || lower.contains("panicked at ");
    (exit_nonzero, exit_zero)
}

fn extract_tool_use_events(
    turn_id: &str,
    name: &str,
    call_id: Option<String>,
    input: Option<&Value>,
    out: &mut Vec<TranscriptToolEvent>,
) {
    let Some(obj) = input.and_then(Value::as_object) else {
        return;
    };
    if is_shell_tool_name(name) {
        if let Some(cmd) = extract_string_field(obj, &["command", "CommandLine", "cmd", "script"]) {
            out.push(TranscriptToolEvent {
                turn_id: turn_id.to_string(),
                kind: ToolEventKind::ShellCall {
                    call_id,
                    command: cmd.to_string(),
                },
            });
        }
        return;
    }
    if is_file_edit_tool_name(name) {
        if let Some(p) = extract_string_field(
            obj,
            &[
                "file_path",
                "path",
                "target_file",
                "TargetFile",
                "Path",
                "AbsolutePath",
                "notebook_path",
            ],
        ) {
            out.push(TranscriptToolEvent {
                turn_id: turn_id.to_string(),
                kind: ToolEventKind::FileEdit {
                    path: p.to_string(),
                },
            });
        } else if let Some(patch) = extract_string_field(obj, &["patch", "input", "diff"]) {
            for line in patch.lines() {
                let t = line.trim();
                let rest = t
                    .strip_prefix("*** Update File:")
                    .or_else(|| t.strip_prefix("*** Add File:"))
                    .or_else(|| t.strip_prefix("*** Delete File:"))
                    .or_else(|| t.strip_prefix("*** Move to:"));
                if let Some(p) = rest.map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(TranscriptToolEvent {
                        turn_id: turn_id.to_string(),
                        kind: ToolEventKind::FileEdit {
                            path: p.to_string(),
                        },
                    });
                }
            }
        }
    }
}

/// Flatten a `tool_result.content` JSON field (either a plain string or an
/// array of `{"type": "text", "text": "..."}` content blocks, matching
/// `mnemo_engine::transcript`) into plain text for exit-code signal scanning
/// (`RB-030.3`).
fn flatten_tool_result_text(val: Option<&Value>) -> String {
    fn push_str(s: &str, out: &mut String) {
        if !s.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(s);
        }
    }
    fn push_value(val: &Value, out: &mut String) {
        match val {
            Value::String(s) => push_str(s, out),
            Value::Array(blocks) => {
                for b in blocks {
                    match b {
                        Value::String(s) => push_str(s, out),
                        Value::Object(obj) => {
                            let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
                            if ty.is_empty() || ty == "text" {
                                if let Some(t) = obj.get("text").and_then(Value::as_str) {
                                    push_str(t, out);
                                }
                            } else if let Some(inner) = obj.get("content") {
                                push_value(inner, out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    if let Some(v) = val {
        push_value(v, &mut out);
    }
    out
}

/// Extract lightweight in-memory tool call/result events from raw transcript
/// JSONL bytes (Claude Code, Cursor, Codex, Devin, and Antigravity shapes).
pub fn extract_tool_events_from_jsonl(buf: &[u8], client: Client) -> Vec<TranscriptToolEvent> {
    let mut events = Vec::new();
    let text = String::from_utf8_lossy(buf);
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = v.as_object() else {
            continue;
        };
        match client {
            Client::Antigravity => {
                let type_tag = obj.get("type").and_then(Value::as_str).unwrap_or("");
                let Some(step_idx) = obj.get("step_index").and_then(Value::as_u64) else {
                    continue;
                };
                let turn_id = format!("step-{step_idx}");
                match type_tag {
                    "PLANNER_RESPONSE" => {
                        if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
                            for call in calls {
                                let name = call.get("name").and_then(Value::as_str).unwrap_or("");
                                let cid = call
                                    .get("id")
                                    .or_else(|| call.get("call_id"))
                                    .and_then(Value::as_str)
                                    .map(String::from);
                                let args = call
                                    .get("arguments")
                                    .or_else(|| call.get("input"))
                                    .or_else(|| call.get("args"));
                                // Handle stringified JSON arguments as well as object arguments.
                                let parsed_args;
                                let arg_val = match args {
                                    Some(Value::String(s)) => {
                                        parsed_args = serde_json::from_str::<Value>(s).ok();
                                        parsed_args.as_ref()
                                    }
                                    other => other,
                                };
                                extract_tool_use_events(&turn_id, name, cid, arg_val, &mut events);
                            }
                        }
                    }
                    "GENERIC" => {
                        let is_error = obj
                            .get("status")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s.eq_ignore_ascii_case("ERROR"))
                            || obj
                                .get("error")
                                .and_then(Value::as_str)
                                .is_some_and(|e| !e.is_empty());
                        let body = obj
                            .get("content")
                            .and_then(Value::as_str)
                            .or_else(|| obj.get("error").and_then(Value::as_str))
                            .unwrap_or("");
                        let (exit_nonzero, exit_zero) = result_text_exit_signals(body);
                        let call_id = obj
                            .get("tool_call_id")
                            .or_else(|| obj.get("call_id"))
                            .and_then(Value::as_str)
                            .map(String::from);
                        events.push(TranscriptToolEvent {
                            turn_id,
                            kind: ToolEventKind::ToolResult {
                                call_id,
                                is_error,
                                exit_nonzero,
                                exit_zero,
                            },
                        });
                    }
                    _ => {}
                }
            }
            Client::ClaudeCode | Client::Cursor | Client::Codex | Client::Devin => {
                let type_tag = obj.get("type").and_then(Value::as_str).unwrap_or("");
                if type_tag != "user" && type_tag != "assistant" {
                    continue;
                }
                let Some(turn_id) = obj.get("uuid").and_then(Value::as_str) else {
                    continue;
                };
                let Some(blocks) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for b in blocks {
                    let Some(bo) = b.as_object() else {
                        continue;
                    };
                    match bo.get("type").and_then(Value::as_str).unwrap_or("") {
                        "tool_use" => {
                            let name = bo.get("name").and_then(Value::as_str).unwrap_or("");
                            let cid = bo.get("id").and_then(Value::as_str).map(String::from);
                            extract_tool_use_events(
                                turn_id,
                                name,
                                cid,
                                bo.get("input"),
                                &mut events,
                            );
                        }
                        "tool_result" => {
                            let is_error =
                                bo.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let cid = bo
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .map(String::from);
                            let body = flatten_tool_result_text(bo.get("content"));
                            let (exit_nonzero, exit_zero) = result_text_exit_signals(&body);
                            events.push(TranscriptToolEvent {
                                turn_id: turn_id.to_string(),
                                kind: ToolEventKind::ToolResult {
                                    call_id: cid,
                                    is_error,
                                    exit_nonzero,
                                    exit_zero,
                                },
                            });
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    events
}

// --- Strict TDD-safe `dead_end.<slug>` detector (`REV-042.2`) ----------------------

/// Split a shell command line into simple chained subcommands on `&&`, `||`, `;`.
fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = cmd.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b';' if !in_single && !in_double => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = i + 1;
            }
            b'&' if !in_single && !in_double && bytes.get(i + 1) == Some(&b'&') => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                i += 1;
                start = i + 1;
            }
            b'|' if !in_single && !in_double && bytes.get(i + 1) == Some(&b'|') => {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                i += 1;
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Parse an explicit `git revert`, `git checkout -- <file>`, or `git restore <file>`
/// subcommand. Returns `(action_label, explicit_file_args)` when matched.
fn parse_git_revert_or_restore(segment: &str) -> Option<(String, Vec<String>)> {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    // Skip leading `ENV=val` prefixes.
    let mut idx = 0usize;
    while idx < tokens.len() && tokens[idx].contains('=') && !tokens[idx].starts_with('-') {
        idx += 1;
    }
    if tokens.get(idx).copied() != Some("git") {
        return None;
    }
    idx += 1;
    // Skip global git flags like `-C <dir>`, `-c k=v`, `--no-pager`.
    while idx < tokens.len() && tokens[idx].starts_with('-') {
        let f = tokens[idx];
        idx += 1;
        if matches!(f, "-C" | "-c" | "--git-dir" | "--work-tree") && idx < tokens.len() {
            idx += 1;
        }
    }
    let sub = tokens.get(idx).copied()?;
    let rest = &tokens[idx + 1..];
    if rest.iter().any(|t| matches!(*t, "--help" | "-h")) {
        return None;
    }

    match sub {
        "revert" => {
            if rest.is_empty() || rest.contains(&"--abort") {
                return None;
            }
            let target = rest
                .iter()
                .find(|t| !t.starts_with('-'))
                .copied()
                .unwrap_or("HEAD");
            Some((format!("git revert {target}"), Vec::new()))
        }
        "checkout" => {
            let sep = rest.iter().position(|t| *t == "--")?;
            let files: Vec<String> = rest[sep + 1..]
                .iter()
                .map(|s| s.trim_matches(['"', '\'']).to_string())
                .filter(|s| !s.is_empty() && !s.starts_with('-'))
                .collect();
            if files.is_empty() {
                return None;
            }
            Some((format!("git checkout -- {}", files.join(" ")), files))
        }
        "restore" => {
            // Pure `--staged` unstage without `--worktree` is not discarding edits.
            let has_staged = rest.iter().any(|t| matches!(*t, "--staged" | "-S"));
            let has_worktree = rest.iter().any(|t| matches!(*t, "--worktree" | "-W"));
            if has_staged && !has_worktree {
                return None;
            }
            let mut files = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                let t = rest[i];
                if t == "--" {
                    for f in &rest[i + 1..] {
                        let cleaned = f.trim_matches(['"', '\'']).to_string();
                        if !cleaned.is_empty() {
                            files.push(cleaned);
                        }
                    }
                    break;
                }
                if t.starts_with('-') {
                    if matches!(t, "-s" | "--source") {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                let cleaned = t.trim_matches(['"', '\'']).to_string();
                if !cleaned.is_empty() {
                    files.push(cleaned);
                }
                i += 1;
            }
            if files.is_empty() {
                return None;
            }
            Some((format!("git restore {}", files.join(" ")), files))
        }
        _ => None,
    }
}

fn is_test_or_build_command(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let mut idx = 0usize;
    while idx < tokens.len() && tokens[idx].contains('=') && !tokens[idx].starts_with('-') {
        idx += 1;
    }
    let Some(prog) = tokens.get(idx).copied() else {
        return false;
    };
    let prog_base = prog.rsplit(['/', '\\']).next().unwrap_or(prog);
    let sub = tokens.get(idx + 1).copied().unwrap_or("");
    let sub2 = tokens.get(idx + 2).copied().unwrap_or("");
    match prog_base {
        "cargo" => matches!(sub, "test" | "check" | "build" | "clippy" | "nextest"),
        "pytest" | "jest" | "vitest" | "rspec" | "tsc" | "mypy" | "eslint" => true,
        "python" | "python3" => sub == "-m" && matches!(sub2, "pytest" | "unittest" | "mypy"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "build" | "check" | "lint")
                || (sub == "run"
                    && matches!(sub2, "test" | "build" | "check" | "lint" | "typecheck"))
        }
        "go" => matches!(sub, "test" | "build" | "vet"),
        "make" => matches!(sub, "test" | "check" | "build"),
        "mvn" | "gradle" | "./gradlew" => matches!(sub, "test" | "build" | "check"),
        "ruff" => sub == "check",
        _ => false,
    }
}

fn normalize_cmd_key(segment: &str) -> String {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let mut idx = 0usize;
    while idx < tokens.len() && tokens[idx].contains('=') && !tokens[idx].starts_with('-') {
        idx += 1;
    }
    tokens[idx..].join(" ").to_ascii_lowercase()
}

#[derive(Default)]
struct TestCycleTracker {
    consecutive_failures: usize,
    max_consecutive_failures: usize,
    resolved_by_pass: bool,
    display_cmd: String,
    last_turn_id: String,
    files: Vec<String>,
}

/// Detect TDD-safe `dead_end.*` candidates from tool events within
/// `new_turn_ids` (the newly ingested turn slice ONLY).
pub fn detect_dead_ends_from_events(
    events: &[TranscriptToolEvent],
    new_turn_ids: &HashSet<&str>,
    repo_root: Option<&Path>,
) -> Vec<AutoStageCandidate> {
    // Filter to events in the newly ingested slice (preserving order).
    let slice: Vec<&TranscriptToolEvent> = events
        .iter()
        .filter(|e| new_turn_ids.contains(e.turn_id.as_str()))
        .collect();
    if slice.is_empty() {
        return Vec::new();
    }

    // Index tool results by `call_id` for O(1) lookup, plus positional fallback.
    let mut result_by_call_id: HashMap<&str, (bool, bool, bool)> = HashMap::new();
    for ev in &slice {
        if let ToolEventKind::ToolResult {
            call_id: Some(cid),
            is_error,
            exit_nonzero,
            exit_zero,
        } = &ev.kind
        {
            result_by_call_id.insert(cid.as_str(), (*is_error, *exit_nonzero, *exit_zero));
        }
    }

    let mut out: Vec<AutoStageCandidate> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut recent_edited_files: Vec<String> = Vec::new();
    let mut trackers: HashMap<String, TestCycleTracker> = HashMap::new();
    let mut tracker_order: Vec<String> = Vec::new();

    for (idx, ev) in slice.iter().enumerate() {
        match &ev.kind {
            ToolEventKind::FileEdit { path } => {
                if let Some(rel) = normalize_path_to_repo_rel(path, repo_root) {
                    recent_edited_files.retain(|x| x != &rel);
                    recent_edited_files.push(rel);
                    if recent_edited_files.len() > MAX_REFS_PER_ITEM {
                        recent_edited_files.remove(0);
                    }
                }
            }
            ToolEventKind::ShellCall { call_id, command } => {
                // Determine paired result (by `call_id` or immediate following ToolResult).
                let paired = call_id
                    .as_deref()
                    .and_then(|cid| result_by_call_id.get(cid).copied())
                    .or_else(|| {
                        slice[idx + 1..].iter().find_map(|next| match &next.kind {
                            ToolEventKind::ToolResult {
                                is_error,
                                exit_nonzero,
                                exit_zero,
                                ..
                            } => Some((*is_error, *exit_nonzero, *exit_zero)),
                            ToolEventKind::ShellCall { .. } => None,
                            ToolEventKind::FileEdit { .. } => None,
                        })
                    });

                for seg in split_shell_segments(command) {
                    // (a) Explicit `git revert`, `git checkout -- <file>`, or `git restore <file>`.
                    if let Some((action_label, explicit_files)) = parse_git_revert_or_restore(seg) {
                        let mut raw_files: Vec<String> = Vec::new();
                        for f in &explicit_files {
                            if let Some(rel) = normalize_path_to_repo_rel(f, repo_root) {
                                if !raw_files.contains(&rel) {
                                    raw_files.push(rel);
                                }
                            }
                        }
                        if raw_files.is_empty() {
                            for f in &recent_edited_files {
                                if !raw_files.contains(f) {
                                    raw_files.push(f.clone());
                                }
                            }
                        }

                        let mut refs = vec![format!("turn:{}", ev.turn_id)];
                        if let Some(root) = repo_root {
                            for rel in &raw_files {
                                if root.join(rel).is_file() {
                                    let r = format!("file:{rel}");
                                    if !refs.contains(&r) {
                                        refs.push(r);
                                        if refs.iter().filter(|x| x.starts_with("file:")).count()
                                            >= MAX_REFS_PER_ITEM
                                        {
                                            break;
                                        }
                                    }
                                }
                            }
                        }

                        let redacted_label = redact::secrets(&action_label).text;
                        let key = normalized_key("dead_end", &redacted_label);
                        if seen_keys.insert(key.clone()) {
                            let content = format!(
                                "Discarded or reverted changes via `{action_label}` during session."
                            );
                            out.push(AutoStageCandidate {
                                key,
                                key_seed: action_label,
                                content,
                                memory_type: MemoryType::Episodic,
                                refs,
                                raw_mentioned_files: raw_files,
                                kind: "dead_end",
                            });
                        }
                        continue;
                    }

                    // (b) Strict TDD-safe test/build failure loop tracking.
                    if is_test_or_build_command(seg) {
                        let Some((is_error, exit_nonzero, exit_zero)) = paired else {
                            continue;
                        };
                        let failed = is_error || (exit_nonzero && !exit_zero);
                        let cmd_key = normalize_cmd_key(seg);
                        if !trackers.contains_key(&cmd_key) {
                            tracker_order.push(cmd_key.clone());
                        }
                        if failed {
                            // Also extract any file paths explicitly named in the command.
                            let cmd_files = extract_candidate_repo_paths(seg, repo_root);
                            let tr = trackers.entry(cmd_key).or_default();
                            tr.consecutive_failures += 1;
                            if tr.consecutive_failures > tr.max_consecutive_failures {
                                tr.max_consecutive_failures = tr.consecutive_failures;
                            }
                            tr.resolved_by_pass = false;
                            tr.display_cmd = seg.to_string();
                            tr.last_turn_id = ev.turn_id.clone();
                            for f in recent_edited_files.iter().chain(cmd_files.iter()) {
                                if !tr.files.contains(f) {
                                    tr.files.push(f.clone());
                                }
                            }
                        } else {
                            // Passing run cancels this command AND any narrower sub-command
                            // covered by it (e.g. `cargo test` passing resolves `cargo test foo`),
                            // and clears the active edit window so already-passing files don't
                            // bleed into a later unrelated failing loop.
                            for (k, tr) in trackers.iter_mut() {
                                if k == &cmd_key || k.starts_with(&format!("{cmd_key} ")) {
                                    tr.consecutive_failures = 0;
                                    tr.resolved_by_pass = true;
                                }
                            }
                            recent_edited_files.clear();
                        }
                    }
                }
            }
            ToolEventKind::ToolResult { .. } => {}
        }
    }

    // Emit unresolved `>= 3` consecutive failing edit/test/build dead ends.
    for cmd_key in tracker_order {
        let Some(tr) = trackers.get(&cmd_key) else {
            continue;
        };
        if tr.max_consecutive_failures < MIN_DEAD_END_FAILURES
            || tr.resolved_by_pass
            || tr.files.is_empty()
        {
            continue;
        }
        let mut refs = vec![format!("turn:{}", tr.last_turn_id)];
        if let Some(root) = repo_root {
            for rel in &tr.files {
                if root.join(rel).is_file() {
                    let r = format!("file:{rel}");
                    if !refs.contains(&r) {
                        refs.push(r);
                        if refs.iter().filter(|x| x.starts_with("file:")).count()
                            >= MAX_REFS_PER_ITEM
                        {
                            break;
                        }
                    }
                }
            }
        }
        let slug_seed = format!("{} {}", tr.files[0], cmd_key);
        let redacted_seed = redact::secrets(&slug_seed).text;
        let key = normalized_key("dead_end", &redacted_seed);
        if seen_keys.insert(key.clone()) {
            let content = format!(
                "Unresolved approach: `{}` failed {} consecutive times while editing {} (no passing run in session).",
                tr.display_cmd,
                tr.max_consecutive_failures,
                tr.files.join(", ")
            );
            out.push(AutoStageCandidate {
                key,
                key_seed: slug_seed,
                content,
                memory_type: MemoryType::Episodic,
                refs,
                raw_mentioned_files: tr.files.clone(),
                kind: "dead_end",
            });
        }
    }

    out
}

/// Scan the newly ingested turn slice (`new_turns`) + its paired raw JSONL
/// tool events for BOTH `dead_end.*` and any missed `lesson.*` user turns.
pub fn collect_from_new_turns(
    new_turns: &[ThreadTurn],
    all_events: &[TranscriptToolEvent],
    repo_root: Option<&Path>,
) -> Vec<AutoStageCandidate> {
    let new_turn_ids: HashSet<&str> = new_turns.iter().map(|t| t.turn_id.as_str()).collect();
    let mut out = detect_dead_ends_from_events(all_events, &new_turn_ids, repo_root);
    let mut seen_keys: HashSet<String> = out.iter().map(|c| c.key.clone()).collect();

    // Scan ONLY `user` turns for missed `lesson.*` directives (never assistant or tool turns).
    for t in new_turns {
        if !t.role.eq_ignore_ascii_case("user") {
            continue;
        }
        if let Some(cand) = detect_lesson_from_user_text(&t.content, Some(&t.turn_id), repo_root) {
            if seen_keys.insert(cand.key.clone()) {
                out.push(cand);
            }
        }
    }
    out
}

/// Apply privacy policy (`PrivacyPolicy` + `redact::secrets` + `.mnemoignore`)
/// to an auto-stage candidate. Returns `None` if the candidate MUST be dropped
/// (e.g., rejected by `policy.privacy` or referencing only ignored files).
pub fn sanitize_candidate_with_policy(
    mut cand: AutoStageCandidate,
    policy: &PrivacyPolicy,
    ws_ignore: &MnemoIgnore,
    repo_root: Option<&Path>,
) -> Option<AutoStageCandidate> {
    // 1. Evaluate `Reject` rules first — any rejected class drops the candidate silently.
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
    if !reject_only
        .evaluate_text(&cand.content)
        .rejected_classes
        .is_empty()
        || !reject_only
            .evaluate_text(&cand.key_seed)
            .rejected_classes
            .is_empty()
    {
        return None;
    }

    // 2. Always redact built-in secrets + active `Redact`-mode PII/custom patterns
    //    on BOTH `content` and `key_seed`, then recompute `cand.key` strictly from
    //    the post-redaction seed (`RB-030.1`) so zero raw or mutated secret/PII
    //    substrings ever reach `_mnemo.key`, sidecar notes, or rendered exports.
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
    let redact_str = |raw: &str| -> String {
        let mut s = redact::secrets(raw).text.into_owned();
        if redact_extra.has_text_rules() {
            s = redact_extra.evaluate_text(&s).text;
        }
        s
    };
    cand.content = redact_str(&cand.content);
    cand.key_seed = redact_str(&cand.key_seed);
    cand.key = normalized_key(cand.kind, &cand.key_seed);

    // 3. Enforce `.mnemoignore` + `policy.ignore` on mentioned files and refs.
    if !cand.raw_mentioned_files.is_empty() {
        let all_ignored = cand
            .raw_mentioned_files
            .iter()
            .all(|f| path_is_ignored(policy, ws_ignore, repo_root, f).is_some());
        if all_ignored {
            return None;
        }
    }
    cand.refs.retain(|r| {
        if let Some(rel) = r.strip_prefix("file:") {
            path_is_ignored(policy, ws_ignore, repo_root, rel).is_none()
        } else {
            true
        }
    });

    Some(cand)
}

/// Deterministic per-session sidecar note name tracking staged keys
/// (`hook.auto-stage.<16-hex>`).
pub fn session_cap_note_name(client: Client, sid: &str) -> String {
    let h = sha2::Sha256::digest(format!("auto-stage:{:?}:{sid}", client).as_bytes());
    let hex: String = h[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("hook.auto-stage.{hex}")
}

/// Parse stored session-staged keys from `v1 key1\tkey2\t...`.
pub fn parse_session_keys(raw: &str) -> Vec<String> {
    let Some(rest) = raw.lines().next().and_then(|l| l.trim().strip_prefix("v1")) else {
        return Vec::new();
    };
    rest.trim()
        .split('\t')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Format stored session-staged keys on a single sidecar line (<= 500 bytes).
pub fn format_session_keys(keys: &[String]) -> String {
    let joined = keys.join("\t");
    if joined.is_empty() {
        "v1".to_string()
    } else {
        format!("v1 {joined}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lesson_detector_matches_true_positives_and_rejects_false_positives() {
        // True positives
        for good in [
            "Never use unwrap() in src/pager.rs",
            "Always use pnpm instead of npm in this repo.",
            "Do not touch Cargo.lock manually",
            "Don't touch src/crypto.rs without bumping format tests",
            "Stop suggesting mocks for store integration tests",
            "Remember that release tags only cut from release branches.",
            "Please never use global mutable state in benchmarks",
        ] {
            let got = detect_lesson_from_user_text(good, Some("t1"), None);
            assert!(got.is_some(), "expected lesson match for: {good:?}");
            let cand = got.unwrap();
            assert!(cand.key.starts_with("lesson."), "{}", cand.key);
            assert_eq!(cand.memory_type, MemoryType::Procedural);
        }

        // Strict false-positive rejections (`REV-042.2`)
        for bad in [
            // Questions
            "Never use unwrap() in src/pager.rs?",
            "Could you never use unwrap() in src/pager.rs",
            "Can you remember that we use pnpm",
            // Conditional / hypothetical prefaces
            "If we never use unwrap() in src/pager.rs, does it panic",
            "When we always use pnpm instead of npm, builds speed up",
            "What if we never use mocks in tests",
            "Suppose we do not touch Cargo.lock",
            // Blockquotes and lists
            "> Never use unwrap() in src/pager.rs",
            "- Never use unwrap() in src/pager.rs",
            "* Do not touch Cargo.lock manually",
            "1. Always use pnpm instead of npm",
            // Pronoun-only targets
            "Do not touch it.",
            "Never use that again.",
            "Stop suggesting this please",
            "Do not modify them anymore",
            // Code fences & URLs & stack traces
            "Never use `foo` here\n```rust\nfn x() {}\n```",
            "Remember that docs are at https://example.com/guide",
            "Never use bad_fn\nstack backtrace:\n  0: foo",
            // Multi-paragraph paste (> 3 non-empty lines)
            "Never use unwrap() in src/pager.rs\nline 2\nline 3\nline 4",
            // Too short (< 15 chars)
            "Never use foo",
            // Mid-sentence trigger (not at line start)
            "By the way we should never use unwrap() in src/pager.rs",
            // Tool markers
            "[tool_result ok, 42 bytes] Never use unwrap() in src/pager.rs",
        ] {
            let got = detect_lesson_from_user_text(bad, None, None);
            assert!(
                got.is_none(),
                "expected FALSE-POSITIVE REJECTION for: {bad:?}, got {got:?}"
            );
        }
    }

    #[test]
    fn dead_end_detector_is_tdd_safe_and_catches_reverts_and_unresolved_loops() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/parser.rs"), "pub fn parse() {}\n").unwrap();

        // 1. TDD red -> red -> red -> green MUST produce ZERO dead ends!
        let tdd_events = vec![
            TranscriptToolEvent {
                turn_id: "t1".into(),
                kind: ToolEventKind::FileEdit {
                    path: "src/parser.rs".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "t2".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("c1".into()),
                    command: "cargo test --test parser".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "t3".into(),
                kind: ToolEventKind::ToolResult {
                    call_id: Some("c1".into()),
                    is_error: true,
                    exit_nonzero: true,
                    exit_zero: false,
                },
            },
            TranscriptToolEvent {
                turn_id: "t4".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("c2".into()),
                    command: "cargo test --test parser".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "t5".into(),
                kind: ToolEventKind::ToolResult {
                    call_id: Some("c2".into()),
                    is_error: true,
                    exit_nonzero: true,
                    exit_zero: false,
                },
            },
            TranscriptToolEvent {
                turn_id: "t6".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("c3".into()),
                    command: "cargo test --test parser".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "t7".into(),
                kind: ToolEventKind::ToolResult {
                    call_id: Some("c3".into()),
                    is_error: true,
                    exit_nonzero: true,
                    exit_zero: false,
                },
            },
            // Passing green run resolves the loop!
            TranscriptToolEvent {
                turn_id: "t8".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("c4".into()),
                    command: "cargo test --test parser".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "t9".into(),
                kind: ToolEventKind::ToolResult {
                    call_id: Some("c4".into()),
                    is_error: false,
                    exit_nonzero: false,
                    exit_zero: true,
                },
            },
        ];
        let all_ids: HashSet<&str> = ["t1", "t2", "t3", "t4", "t5", "t6", "t7", "t8", "t9"]
            .into_iter()
            .collect();
        let tdd_out = detect_dead_ends_from_events(&tdd_events, &all_ids, Some(root));
        assert!(
            tdd_out.is_empty(),
            "TDD red->red->red->green must stage ZERO dead ends, got: {tdd_out:?}"
        );

        // 2. Same 3 failures WITHOUT the passing green run -> stages ONE dead_end!
        let unresolved_ids: HashSet<&str> = ["t1", "t2", "t3", "t4", "t5", "t6", "t7"]
            .into_iter()
            .collect();
        let unres_out = detect_dead_ends_from_events(&tdd_events, &unresolved_ids, Some(root));
        assert_eq!(unres_out.len(), 1, "{unres_out:?}");
        assert!(unres_out[0].key.starts_with("dead_end."));
        assert!(unres_out[0]
            .refs
            .contains(&"file:src/parser.rs".to_string()));

        // 3. Explicit `git checkout -- src/parser.rs` & `git restore src/parser.rs` -> stages dead_end!
        let rev_events = vec![
            TranscriptToolEvent {
                turn_id: "r1".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("rc1".into()),
                    command: "git checkout -- src/parser.rs".into(),
                },
            },
            TranscriptToolEvent {
                turn_id: "r2".into(),
                kind: ToolEventKind::ShellCall {
                    call_id: Some("rc2".into()),
                    command: "git restore src/parser.rs".into(),
                },
            },
        ];
        let rev_ids: HashSet<&str> = ["r1", "r2"].into_iter().collect();
        let rev_out = detect_dead_ends_from_events(&rev_events, &rev_ids, Some(root));
        assert_eq!(rev_out.len(), 2, "{rev_out:?}");
        assert!(rev_out[0].refs.contains(&"file:src/parser.rs".to_string()));
        assert!(rev_out[0].refs.contains(&"turn:r1".to_string()));
    }
}
