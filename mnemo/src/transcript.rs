//! Phase 12.7a transcript parsers.
//!
//! Turns a file on disk (or an in-memory reader) into a `Vec<ThreadTurn>`
//! the [`crate::Mnemo::ingest_thread`] path expects. Two formats land in
//! v0.9.0; the general shape is one JSON object per line.
//!
//! * [`TranscriptFormat::JsonlGeneric`] — the documented shape anyone
//!   can produce:
//!   ```json
//!   {"turn_id": "...", "role": "user", "content": "...", "timestamp": 1234567890}
//!   ```
//!   `timestamp` is optional (unix seconds). Unknown keys are ignored.
//!
//! * [`TranscriptFormat::ClaudeCodeJsonl`] — Claude Code writes its
//!   session transcripts at `~/.claude/projects/<project>/<session>.jsonl`
//!   with one JSON object per line. Each line is tagged with a `type`
//!   field (`"message"`, `"system"`, `"tool_use"`, …) and carries a
//!   `uuid` the parser uses as `turn_id`. Only `type == "user"` or
//!   `type == "assistant"` lines yield turns; every other line type is
//!   skipped so new line types don't break the parser.

//! * [`TranscriptFormat::AntigravityJsonl`] — Google Antigravity writes its
//!   session transcripts to `transcript.jsonl` with one JSON object per line
//!   (`step_index`, `source`, `type`, `status`, `created_at`, `content`,
//!   `thinking`, `tool_calls`, `error`). Each retained step gets deterministic
//!   `turn_id` `"step-<step_index>"` for idempotent incremental saves.

use std::io::{BufRead, BufReader, Read};

use serde_json::Value;

use crate::error::{MnemoError, Result};
use crate::memory::ThreadTurn;

/// The supported transcript shapes for [`read_transcript`] /
/// `mnemo thread ingest --format …`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptFormat {
    /// `{"turn_id": …, "role": …, "content": …, "timestamp"?: …}` per line.
    JsonlGeneric,
    /// Claude Code's `~/.claude/projects/<p>/<s>.jsonl` shape; see the
    /// module docs.
    ClaudeCodeJsonl,
    /// Google Antigravity's `transcript.jsonl` shape (`step_index`, `source`,
    /// `type`, `content`/`tool_calls`/`error`); see the module docs.
    AntigravityJsonl,
}

impl TranscriptFormat {
    /// Parse a `--format` string. Case-insensitive; accepts `jsonl`,
    /// `claude-code-jsonl` (`claude_code_jsonl`), and `antigravity-jsonl`
    /// (`antigravity_jsonl`).
    pub fn parse(s: &str) -> Option<TranscriptFormat> {
        match s.to_ascii_lowercase().as_str() {
            "jsonl" => Some(TranscriptFormat::JsonlGeneric),
            "claude-code-jsonl" | "claude_code_jsonl" => Some(TranscriptFormat::ClaudeCodeJsonl),
            "antigravity-jsonl" | "antigravity_jsonl" => Some(TranscriptFormat::AntigravityJsonl),
            _ => None,
        }
    }
}

/// What a Claude Code transcript's tool results keep (12.2 step 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolResults {
    /// The body, as `[tool_result ok|error] <body>` (what ingest always
    /// kept).
    #[default]
    Full,
    /// Only a marker with the body's size, `[tool_result ok|error, N
    /// bytes]`: tool output is where most secrets land, and most of a
    /// transcript's size. The hooks' ingest uses it.
    Omit,
}

/// How [`read_transcript_with`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TranscriptOptions {
    /// What tool results keep.
    pub tool_results: ToolResults,
    /// Skip a line that isn't JSON or isn't a valid turn, instead of
    /// failing: the hooks read a transcript the client may be writing, so
    /// its last line can be half written.
    pub lenient: bool,
}

/// Read a transcript from any `Read` in the given format and return the
/// turns in file order. Non-matching / unrecognized line types are
/// skipped silently (Claude Code adds new `type` values over time).
pub fn read_transcript<R: Read>(reader: R, format: TranscriptFormat) -> Result<Vec<ThreadTurn>> {
    read_transcript_with(reader, format, TranscriptOptions::default())
}

/// [`read_transcript`] with [`TranscriptOptions`].
pub fn read_transcript_with<R: Read>(
    reader: R,
    format: TranscriptFormat,
    opts: TranscriptOptions,
) -> Result<Vec<ThreadTurn>> {
    let mut out = Vec::new();
    for (lineno, line) in BufReader::new(reader).lines().enumerate() {
        let line = match line {
            Ok(l) => l,
            // Not UTF-8 (a cut in the middle of a character, say).
            Err(e) if opts.lenient && e.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(e) => return Err(MnemoError::Io(e)),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let v: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) if opts.lenient => continue,
            Err(e) => {
                return Err(MnemoError::Invalid(format!(
                    "transcript line {}: invalid JSON: {e}",
                    lineno + 1
                )))
            }
        };
        let turn = match format {
            TranscriptFormat::JsonlGeneric => parse_generic_line(&v),
            TranscriptFormat::ClaudeCodeJsonl => parse_claude_code_line(&v, opts.tool_results),
            TranscriptFormat::AntigravityJsonl => parse_antigravity_line(&v, opts.tool_results),
        };
        match turn {
            Ok(Some(t)) => out.push(t),
            Ok(None) => {}
            Err(_) if opts.lenient => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

fn parse_generic_line(v: &Value) -> Result<Option<ThreadTurn>> {
    let obj = v.as_object().ok_or_else(|| {
        MnemoError::Invalid("transcript: generic jsonl line must be a JSON object".into())
    })?;
    let turn_id = obj
        .get("turn_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            MnemoError::Invalid("transcript: generic jsonl line missing 'turn_id' (string)".into())
        })?
        .to_string();
    let role = obj
        .get("role")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            MnemoError::Invalid("transcript: generic jsonl line missing 'role' (string)".into())
        })?
        .to_string();
    let content = obj
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            MnemoError::Invalid("transcript: generic jsonl line missing 'content' (string)".into())
        })?
        .to_string();
    let timestamp = obj.get("timestamp").and_then(|v| v.as_i64());
    Ok(Some(ThreadTurn {
        turn_id,
        role,
        content,
        timestamp,
    }))
}

/// Parse one Claude Code jsonl line. Returns `None` for any line that
/// isn't a user/assistant message (system init records, tool_use
/// scaffolding, etc.) so new line types added upstream don't break
/// ingest.
///
/// Expected shape (trimmed to the fields we read):
/// ```json
/// {"type": "user", "uuid": "…", "message": {"role": "user", "content": "…"}}
/// {"type": "assistant", "uuid": "…", "message": {"role": "assistant", "content": [{"type":"text","text":"…"}]}}
/// ```
///
/// `message.content` can be either a plain string (older captures) or a
/// list of content blocks each with `{"type": "text", "text": "…"}`.
/// Non-text blocks (tool_use, tool_result, image) are flattened into a
/// readable text summary so the archive stays browsable without being
/// lossless about the original block structure.
fn parse_claude_code_line(v: &Value, tool_results: ToolResults) -> Result<Option<ThreadTurn>> {
    let obj = match v.as_object() {
        Some(o) => o,
        None => return Ok(None),
    };
    let type_tag = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if type_tag != "user" && type_tag != "assistant" {
        // Skip system init, summary, and other non-message types.
        return Ok(None);
    }
    let turn_id = obj
        .get("uuid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            MnemoError::Invalid("transcript: claude-code-jsonl message missing 'uuid'".into())
        })?;
    let message = obj
        .get("message")
        .and_then(|v| v.as_object())
        .ok_or_else(|| {
            MnemoError::Invalid(
                "transcript: claude-code-jsonl message missing 'message' object".into(),
            )
        })?;
    let role = message
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or(type_tag)
        .to_string();
    let content = match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => flatten_blocks(blocks, tool_results),
        _ => String::new(),
    };
    // Timestamps in Claude Code jsonl live under `message.timestamp`
    // (ISO 8601) or the line's top-level `timestamp`. Convert ISO 8601
    // to unix seconds with a minimal parser; on any failure, let the
    // ingest path pick `now()`.
    let timestamp = obj
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(parse_iso8601_secs)
        .or_else(|| {
            message
                .get("timestamp")
                .and_then(|v| v.as_str())
                .and_then(parse_iso8601_secs)
        });
    Ok(Some(ThreadTurn {
        turn_id,
        role,
        content,
        timestamp,
    }))
}

/// Strip Antigravity's `<USER_REQUEST>...</USER_REQUEST>` wrapper cleanly,
/// including leading `<CONTEXT_SUMMARY>...</CONTEXT_SUMMARY>` blocks, trailing
/// `<ADDITIONAL_METADATA>` / `<USER_SETTINGS_CHANGE>` blocks, and truncated
/// turns that lack a closing `</USER_REQUEST>` tag.
fn strip_user_request_tags(s: &str) -> String {
    let t = s.trim();
    if let Some(open_idx) = t.find("<USER_REQUEST>") {
        let after_open = &t[open_idx + "<USER_REQUEST>".len()..];
        let body = if let Some(close_idx) = after_open.find("</USER_REQUEST>") {
            &after_open[..close_idx]
        } else {
            let cut = ["<ADDITIONAL_METADATA>", "<USER_SETTINGS_CHANGE>"]
                .iter()
                .filter_map(|tag| after_open.find(tag))
                .min();
            match cut {
                Some(i) => &after_open[..i],
                None => after_open,
            }
        };
        return body.trim().to_string();
    }
    let cut = ["<ADDITIONAL_METADATA>", "<USER_SETTINGS_CHANGE>"]
        .iter()
        .filter_map(|tag| t.find(tag))
        .min();
    match cut {
        Some(i) => t[..i].trim().to_string(),
        None => t.to_string(),
    }
}

/// Parse one Antigravity `transcript.jsonl` line (`REV-026.1`).
///
/// Retained step types:
/// - `USER_INPUT` with `source == "USER_EXPLICIT"` (or absent): strips
///   `<USER_REQUEST>...</USER_REQUEST>` tags cleanly; role `"user"`.
/// - `PLANNER_RESPONSE` with `source == "MODEL"` (or absent): captures
///   non-empty `content` and flattens `tool_calls` to `[tool_use name=…]`
///   markers; ignores `thinking`; skips thinking-only steps; role `"assistant"`.
/// - `GENERIC` (tool outputs): omitted under [`ToolResults::Omit`], kept as
///   `[tool_result ok|error] <body>` under [`ToolResults::Full`]; role `"tool"`.
///
/// `CHECKPOINT`, `SYSTEM_MESSAGE`, `ERROR_MESSAGE`, and any unrecognized step
/// types return `Ok(None)`. `turn_id` is `"step-<step_index>"` for
/// deterministic idempotent incremental saves.
fn parse_antigravity_line(v: &Value, tool_results: ToolResults) -> Result<Option<ThreadTurn>> {
    let obj = match v.as_object() {
        Some(o) => o,
        None => return Ok(None),
    };
    let type_tag = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let source = obj.get("source").and_then(|v| v.as_str());
    let timestamp = obj
        .get("created_at")
        .and_then(|v| v.as_str())
        .and_then(parse_iso8601_secs);

    let step_index = || -> Result<u64> {
        obj.get("step_index")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                MnemoError::Invalid(
                    "transcript: antigravity-jsonl step missing 'step_index' (u64)".into(),
                )
            })
    };

    match type_tag {
        "USER_INPUT" => {
            if source.is_some_and(|s| s != "USER_EXPLICIT") {
                return Ok(None);
            }
            let idx = step_index()?;
            let raw = obj.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let content = strip_user_request_tags(raw);
            if content.is_empty() {
                return Ok(None);
            }
            Ok(Some(ThreadTurn {
                turn_id: format!("step-{idx}"),
                role: "user".to_string(),
                content,
                timestamp,
            }))
        }
        "PLANNER_RESPONSE" => {
            if source.is_some_and(|s| s != "MODEL") {
                return Ok(None);
            }
            let idx = step_index()?;
            let mut out = String::new();
            if let Some(s) = obj.get("content").and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    out.push_str(t);
                }
            }
            if let Some(calls) = obj.get("tool_calls").and_then(|v| v.as_array()) {
                for call in calls {
                    let name = call
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|n| !n.is_empty())
                        .unwrap_or("?");
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&format!("[tool_use name={name}]"));
                }
            }
            if out.is_empty() {
                // Thinking-only or empty step: ignore `thinking`.
                return Ok(None);
            }
            Ok(Some(ThreadTurn {
                turn_id: format!("step-{idx}"),
                role: "assistant".to_string(),
                content: out,
                timestamp,
            }))
        }
        "GENERIC" => {
            if tool_results == ToolResults::Omit {
                return Ok(None);
            }
            let idx = step_index()?;
            let is_error = obj
                .get("status")
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("ERROR"))
                || obj
                    .get("error")
                    .and_then(|v| v.as_str())
                    .is_some_and(|e| !e.is_empty());
            let status = if is_error { "error" } else { "ok" };
            let body = obj
                .get("content")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    obj.get("error")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                });
            let content = match body {
                Some(b) => format!("[tool_result {status}] {b}"),
                None => format!("[tool_result {status}]"),
            };
            Ok(Some(ThreadTurn {
                turn_id: format!("step-{idx}"),
                role: "tool".to_string(),
                content,
                timestamp,
            }))
        }
        // Skip CHECKPOINT, SYSTEM_MESSAGE, ERROR_MESSAGE, and unknown future step types.
        _ => Ok(None),
    }
}

/// Flatten a Claude Code `message.content` array of blocks into a
/// single string. Text blocks come through verbatim; other block types
/// are rendered as short readable summaries so the archive is
/// grep-able (`[tool_use name=Bash]`, `[tool_result ok]`, `[image]`).
fn flatten_blocks(blocks: &[Value], tool_results: ToolResults) -> String {
    let mut out = String::new();
    for b in blocks {
        let Some(obj) = b.as_object() else {
            continue;
        };
        let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match t {
            "text" => {
                if let Some(s) = obj.get("text").and_then(|v| v.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(s);
                }
            }
            "tool_use" => {
                let name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("[tool_use name={name}]"));
            }
            "tool_result" => {
                let is_error = obj
                    .get("is_error")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let status = if is_error { "error" } else { "ok" };
                let inner = obj.get("content").and_then(|c| match c {
                    Value::String(s) => Some(s.clone()),
                    Value::Array(nested) => Some(flatten_blocks(nested, tool_results)),
                    _ => None,
                });
                if !out.is_empty() {
                    out.push('\n');
                }
                match (inner, tool_results) {
                    (Some(body), ToolResults::Full) => {
                        out.push_str(&format!("[tool_result {status}] {body}"))
                    }
                    (inner, ToolResults::Omit) => out.push_str(&format!(
                        "[tool_result {status}, {} bytes]",
                        inner.map_or(0, |b| b.len())
                    )),
                    (None, ToolResults::Full) => out.push_str(&format!("[tool_result {status}]")),
                }
            }
            "image" => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str("[image]");
            }
            other => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("[{other}]"));
            }
        }
    }
    out
}

/// v0.16.1: whether `content` is only the markers [`flatten_blocks`] makes
/// for blocks it doesn't keep, one per line: `[tool_use name=…]`,
/// `[tool_result ok|error]`, `[tool_result ok|error, N bytes]`, `[image]`,
/// or `[<type>]` for any other block type (`[thinking]`,
/// `[redacted_thinking]`). Empty lines don't count; anything else (any
/// text, or a tool result kept in full) does. Empty content isn't
/// marker-only.
pub(crate) fn is_marker_only(content: &str) -> bool {
    let mut any = false;
    for line in content.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if !is_marker(l) {
            return false;
        }
        any = true;
    }
    any
}

/// v0.24.0 (`REV-027.3`, `decision.turn-markers-fold`): strict UTF-8 byte cap
/// on any folded marker-only summary line so long 20-100+ tool runs never bloat
/// a single turn record.
pub const FOLDED_MARKER_SUMMARY_MAX_BYTES: usize = 512;

fn is_marker(l: &str) -> bool {
    let Some(inner) = l.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
        return false;
    };
    if let Some(name) = inner.strip_prefix("tool_use name=") {
        return !name.is_empty() && !name.contains([']', '[', ' ']);
    }
    if let Some(rest) = inner.strip_prefix("tool_result ") {
        let (status, size) = match rest.split_once(", ") {
            Some((s, n)) => (s, Some(n)),
            None => (rest, None),
        };
        return matches!(status, "ok" | "error")
            && size.is_none_or(|n| {
                n.strip_suffix(" bytes")
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
            });
    }
    if inner.starts_with("folded ") && inner.contains(" tool step") {
        return true;
    }
    !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// v0.24.0 (`decision.turn-markers-fold`, `REV-027.3`): fold one or more
/// marker-only turn contents (and any already-folded `[folded N tool steps: …]`
/// line) into a compact summary capped strictly at
/// [`FOLDED_MARKER_SUMMARY_MAX_BYTES`] (512 bytes), e.g.:
/// `[folded 14 tool steps: run_command x8, read_file x6]`.
pub(crate) fn format_folded_marker_summary(contents: &[&str]) -> String {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut total_steps: usize = 0;

    for content in contents {
        for raw_line in content.lines() {
            let l = raw_line.trim();
            if l.is_empty() {
                continue;
            }
            let Some(inner) = l.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
                continue;
            };
            if let Some(rest) = inner.strip_prefix("folded ") {
                // Re-parse an already-folded summary so compaction stays exact and bounded.
                if let Some((num_part, tail)) = rest.split_once(' ') {
                    if let Ok(n) = num_part.parse::<usize>() {
                        total_steps = total_steps.saturating_add(n);
                    }
                    if let Some((_, list)) = tail.split_once(": ") {
                        for item in list.split(", ") {
                            let item = item.trim();
                            if item.starts_with('+') && item.ends_with(" more") {
                                continue;
                            }
                            if let Some((label, cnt_s)) = item.rsplit_once(" x") {
                                if let Ok(c) = cnt_s.parse::<usize>() {
                                    *counts.entry(label.to_string()).or_insert(0) += c;
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            if let Some(name) = inner.strip_prefix("tool_use name=") {
                *counts.entry(name.to_string()).or_insert(0) += 1;
                total_steps += 1;
            } else if let Some(rest) = inner.strip_prefix("tool_result ") {
                let status = rest.split_once(", ").map_or(rest, |(s, _)| s);
                let label = if status == "error" {
                    "tool_result(error)"
                } else {
                    "tool_result(ok)"
                };
                *counts.entry(label.to_string()).or_insert(0) += 1;
                total_steps += 1;
            } else {
                *counts.entry(inner.to_string()).or_insert(0) += 1;
                total_steps += 1;
            }
        }
    }

    if total_steps == 0 {
        total_steps = contents.len().max(1);
    }
    let step_word = if total_steps == 1 {
        "tool step"
    } else {
        "tool steps"
    };
    let prefix = format!("[folded {total_steps} {step_word}");
    if counts.is_empty() {
        return format!("{prefix}]");
    }

    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = format!("{prefix}: ");
    let total_kinds = ranked.len();
    for (idx, (label, count)) in ranked.iter().enumerate() {
        let remaining_after = total_kinds - idx - 1;
        let sep = if idx == 0 { "" } else { ", " };
        let piece = format!("{label} x{count}");
        // Reserve room for closing `]` (or `, +N more]` if later items get truncated).
        let reserve_tail = if remaining_after > 0 {
            format!(", +{remaining_after} more]").len()
        } else {
            1
        };
        if out.len() + sep.len() + piece.len() + reserve_tail <= FOLDED_MARKER_SUMMARY_MAX_BYTES {
            out.push_str(sep);
            out.push_str(&piece);
        } else {
            let omitted = total_kinds - idx;
            let more = if idx == 0 {
                // Even the first label was huge: clip label at a UTF-8 char boundary.
                let suffix = format!(" x{count}");
                let max_label =
                    FOLDED_MARKER_SUMMARY_MAX_BYTES.saturating_sub(out.len() + suffix.len() + 1);
                let mut cut = 0usize;
                for (bi, _) in label.char_indices() {
                    if bi > max_label {
                        break;
                    }
                    cut = bi;
                }
                if cut > 0 {
                    out.push_str(&label[..cut]);
                    out.push_str(&suffix);
                    break;
                }
                format!("+{omitted} more")
            } else {
                format!(", +{omitted} more")
            };
            if out.len() + more.len() < FOLDED_MARKER_SUMMARY_MAX_BYTES {
                out.push_str(&more);
            }
            break;
        }
    }
    out.push(']');
    debug_assert!(out.len() <= FOLDED_MARKER_SUMMARY_MAX_BYTES);
    out
}

/// v0.24.0 (`status.backlog-small` 18, `REV-027.3`): whether a turn consists
/// solely of harness-injected wrapper blocks (`<task-notification>...</task-notification>`
/// or Antigravity `<SYSTEM_MESSAGE>...</SYSTEM_MESSAGE>`), so hooks skip saving
/// noisy harness notifications into thread recall.
pub fn is_harness_only_turn(content: &str) -> bool {
    let mut rest = content.trim();
    if rest.is_empty() {
        return false;
    }
    let mut matched = false;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return matched;
        }
        // Antigravity precedes `<SYSTEM_MESSAGE>` blocks with a fixed
        // boilerplate notice line; strip that line only when followed by a
        // `<SYSTEM_MESSAGE>` block.
        if rest.starts_with("The following is a <SYSTEM_MESSAGE> not actually sent by the user.") {
            if let Some(nl) = rest.find('\n') {
                let after_line = rest[nl + 1..].trim_start();
                if after_line.starts_with("<SYSTEM_MESSAGE>") {
                    rest = after_line;
                    continue;
                }
            }
            return false;
        }
        if let Some(after) = rest.strip_prefix("<task-notification>") {
            matched = true;
            if let Some(end) = after.find("</task-notification>") {
                rest = &after[end + "</task-notification>".len()..];
            } else {
                // Truncated notification block with no other text.
                return true;
            }
        } else if let Some(after) = rest.strip_prefix("<SYSTEM_MESSAGE>") {
            matched = true;
            if let Some(end) = after.find("</SYSTEM_MESSAGE>") {
                rest = &after[end + "</SYSTEM_MESSAGE>".len()..];
            } else {
                return true;
            }
        } else {
            return false;
        }
    }
}

/// Minimal ISO 8601 parser — enough for Claude Code's
/// `"2026-11-07T01:23:45.678Z"` shape. Returns unix seconds when the
/// string parses cleanly; `None` otherwise (the caller falls back to
/// `now()`, which keeps ordering correct within a single ingest).
fn parse_iso8601_secs(s: &str) -> Option<i64> {
    // Accept "YYYY-MM-DDTHH:MM:SS[.fraction][Z|±HH:MM]".
    let bytes = s.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[10] != b'T' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;
    Some(
        days_from_civil(year, month, day) * 86_400
            + hour as i64 * 3600
            + minute as i64 * 60
            + second as i64,
    )
}

/// Howard Hinnant's `days_from_civil` — days since 1970-01-01 (Unix
/// epoch) for a civil date. Used by the ISO 8601 parser above; keeps
/// us out of any chrono / time dependency for v0.9.0.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v0.16.1.
    #[test]
    fn marker_only_content() {
        for yes in [
            "[thinking]",
            "[redacted_thinking]\n[tool_use name=Read]",
            "[tool_use name=mcp__mnemo__remember]",
            "[tool_result ok, 30 bytes]",
            "[tool_result error]",
            "\n[image]\n\n  [tool_result ok, 0 bytes]  \n",
        ] {
            assert!(is_marker_only(yes), "{yes:?}");
        }
        for no in [
            "",
            "   \n",
            "It deploys to staging-7.\n[tool_use name=Bash]",
            "[tool_result ok] the whole body, kept in full",
            "[tool_result maybe, 3 bytes]",
            "[tool_result ok, many bytes]",
            "[Thinking]",
            "[see the docs]",
            "[]",
            "[tool_use name=]",
            "a [thinking] b",
            "[thinking] ok",
        ] {
            assert!(!is_marker_only(no), "{no:?}");
        }
    }

    #[test]
    fn jsonl_generic_round_trip() {
        let src = r#"
{"turn_id":"a","role":"user","content":"hi","timestamp":1700000000}
{"turn_id":"b","role":"assistant","content":"hello"}
"#;
        let turns = read_transcript(src.as_bytes(), TranscriptFormat::JsonlGeneric).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_id, "a");
        assert_eq!(turns[0].role, "user");
        assert_eq!(turns[0].timestamp, Some(1_700_000_000));
        assert_eq!(turns[1].timestamp, None);
    }

    #[test]
    fn claude_code_jsonl_skips_non_message_types() {
        let src = r#"{"type":"system","uuid":"sys-1","content":"init"}
{"type":"user","uuid":"u-1","message":{"role":"user","content":"hi"}}
{"type":"assistant","uuid":"a-1","message":{"role":"assistant","content":[{"type":"text","text":"hey"}]}}
"#;
        let turns = read_transcript(src.as_bytes(), TranscriptFormat::ClaudeCodeJsonl).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_id, "u-1");
        assert_eq!(turns[1].content, "hey");
    }

    #[test]
    fn claude_code_flattens_tool_use_and_tool_result() {
        let src = r#"{"type":"assistant","uuid":"a","message":{"role":"assistant","content":[{"type":"text","text":"let me run:"},{"type":"tool_use","id":"t","name":"Bash","input":{}}]}}
{"type":"user","uuid":"u","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"ok\n","is_error":false}]}}
"#;
        let turns = read_transcript(src.as_bytes(), TranscriptFormat::ClaudeCodeJsonl).unwrap();
        assert_eq!(turns.len(), 2);
        assert!(turns[0].content.contains("let me run:"));
        assert!(turns[0].content.contains("[tool_use name=Bash]"));
        assert!(turns[1].content.contains("[tool_result ok]"));
    }

    #[test]
    fn antigravity_jsonl_parses_live_step_shapes_and_omits_noise() {
        assert_eq!(
            TranscriptFormat::parse("antigravity-jsonl"),
            Some(TranscriptFormat::AntigravityJsonl)
        );
        assert_eq!(
            TranscriptFormat::parse("ANTIGRAVITY_JSONL"),
            Some(TranscriptFormat::AntigravityJsonl)
        );
        let src = r##"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-07T19:42:39Z","content":"<USER_REQUEST>\nFix the failing unit test in auth.rs\n</USER_REQUEST>"}
{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-07T19:42:40Z","thinking":"Secret chain of thought that must be ignored","tool_calls":[{"name":"read_file","args":{"Path":"/repo/auth.rs"}},{"name":"run_command","args":{"CommandLine":"cargo test"}}]}
{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-07T19:42:41Z","content":"test result: FAILED. token=ghp_1234567890"}
{"step_index":3,"source":"MODEL","type":"GENERIC","status":"ERROR","created_at":"2026-12-07T19:42:42Z","error":"exit status 1","content":"command failed"}
{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-07T19:42:43Z","content":"<SYSTEM_MESSAGE>background task</SYSTEM_MESSAGE>"}
{"step_index":5,"source":"SYSTEM","type":"CHECKPOINT","status":"DONE","created_at":"2026-12-07T19:42:44Z","content":"# Resuming from a compaction"}
{"step_index":6,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-12-07T19:42:45Z","error":"HTTP 503"}
{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-07T19:42:46Z","thinking":"Only thinking, no content or tool_calls"}
{"step_index":8,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-07T19:42:47Z","thinking":"Final reasoning ignored","content":"Fixed the off-by-one check in auth.rs and tests pass."}
{"step_index":9,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-07T19:42:48Z","content":"Running one more check.","tool_calls":[{"name":"run_command","args":{}}]}
{"step_index":10,"source":"SYSTEM","type":"USER_INPUT","status":"DONE","created_at":"2026-12-07T19:42:49Z","content":"internal system injection"}
{"step_index":11,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-07T19:42:50Z","content":"<USER_REQUEST>\nTruncated long prompt..."}
"##;
        // With ToolResults::Omit (the hook default): GENERIC tool outputs are omitted.
        let omitted = read_transcript_with(
            src.as_bytes(),
            TranscriptFormat::AntigravityJsonl,
            TranscriptOptions {
                tool_results: ToolResults::Omit,
                lenient: false,
            },
        )
        .unwrap();
        let ids: Vec<&str> = omitted.iter().map(|t| t.turn_id.as_str()).collect();
        assert_eq!(ids, vec!["step-0", "step-1", "step-8", "step-9", "step-11"]);
        // Step 0: USER_INPUT with <USER_REQUEST> stripped cleanly.
        assert_eq!(omitted[0].role, "user");
        assert_eq!(omitted[0].content, "Fix the failing unit test in auth.rs");
        assert_eq!(
            omitted[0].timestamp,
            parse_iso8601_secs("2026-12-07T19:42:39Z")
        );
        // Step 1: intermediate tool_calls turn without content -> marker-only, thinking ignored.
        assert_eq!(omitted[1].role, "assistant");
        assert_eq!(
            omitted[1].content,
            "[tool_use name=read_file]\n[tool_use name=run_command]"
        );
        assert!(is_marker_only(&omitted[1].content));
        // Step 8: final reply with thinking ignored.
        assert_eq!(omitted[2].role, "assistant");
        assert_eq!(
            omitted[2].content,
            "Fixed the off-by-one check in auth.rs and tests pass."
        );
        assert!(!omitted[2].content.contains("Final reasoning"));
        // Step 9: content + tool_calls together.
        assert_eq!(
            omitted[3].content,
            "Running one more check.\n[tool_use name=run_command]"
        );
        assert!(!is_marker_only(&omitted[3].content));
        // Step 11: truncated USER_REQUEST strips leading tag cleanly.
        assert_eq!(omitted[4].content, "Truncated long prompt...");

        // With ToolResults::Full: GENERIC steps are kept with ok/error markers.
        let full = read_transcript(src.as_bytes(), TranscriptFormat::AntigravityJsonl).unwrap();
        let full_ids: Vec<&str> = full.iter().map(|t| t.turn_id.as_str()).collect();
        assert_eq!(
            full_ids,
            vec!["step-0", "step-1", "step-2", "step-3", "step-8", "step-9", "step-11"]
        );
        assert_eq!(full[2].role, "tool");
        assert!(full[2]
            .content
            .starts_with("[tool_result ok] test result: FAILED."));
        assert_eq!(full[3].role, "tool");
        assert_eq!(full[3].content, "[tool_result error] command failed");
    }

    #[test]
    fn antigravity_jsonl_lenient_skips_partial_last_line_and_missing_step_index() {
        let src = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>hello</USER_REQUEST>"}
{"source":"MODEL","type":"PLANNER_RESPONSE","content":"missing step_index"}
{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"half written"#;
        // Strict mode rejects missing step_index.
        assert!(read_transcript(src.as_bytes(), TranscriptFormat::AntigravityJsonl).is_err());
        // Lenient mode keeps valid step-0 and skips both malformed lines.
        let turns = read_transcript_with(
            src.as_bytes(),
            TranscriptFormat::AntigravityJsonl,
            TranscriptOptions {
                tool_results: ToolResults::Omit,
                lenient: true,
            },
        )
        .unwrap();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].turn_id, "step-0");
        assert_eq!(turns[0].content, "hello");
    }

    #[test]
    fn rb023_2_antigravity_strips_context_summary_and_trailing_metadata_wrappers() {
        let src = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nFix RB-023.2 cleanly\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-08T01:00:00-08:00\n</ADDITIONAL_METADATA>"}
{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<CONTEXT_SUMMARY>\nPrior session summary...\n</CONTEXT_SUMMARY>\n<USER_REQUEST>\nContinue with tests\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime=now\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nmode=auto\n</USER_SETTINGS_CHANGE>"}
{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>\nTruncated without closing tag\n<ADDITIONAL_METADATA>\nignored\n</ADDITIONAL_METADATA>"}"#;

        let turns = read_transcript(src.as_bytes(), TranscriptFormat::AntigravityJsonl).unwrap();
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].content, "Fix RB-023.2 cleanly");
        assert_eq!(turns[1].content, "Continue with tests");
        assert_eq!(turns[2].content, "Truncated without closing tag");
    }
}
