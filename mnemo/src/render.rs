//! v0.28.0 (`spec.v0280` rev 2, `REV-034.4`, `REV-036.3`):
//! Template-free deterministic projection (`mnemo render`) to Markdown tables
//! or RFC-4180 CSV with unconditional OWASP formula-injection neutralization.
//!
//! Strictly non-relational: fixed column projection over keyed prefix or pinned
//! invariants — zero SQL, schemas, joins, or template DSL.
//!
//! Privacy & security guarantees:
//! - Strictly read-only, enforcing [`VisibilitySet::DEFAULT`] (NEVER emits
//!   `Visibility::Private` records or unverified `SECURITY` findings).
//! - Runs [`crate::redact::sanitize_for_share`] (secrets + OS home paths) on
//!   every emitted text field.
//! - Unconditional OWASP CSV formula-injection neutralization: any CSV cell
//!   whose raw or leading-whitespace-trimmed text starts with `=`, `+`, `-`,
//!   `@`, `\t`, or `\r` is prefixed with a single quote (`'`) inside RFC-4180
//!   double quotes.
//! - Safe Markdown table escaping (`\`, `|`, newlines).

use serde::Serialize;
use serde_json::Value;
use ulid::Ulid;

use crate::error::{MnemoError, Result};
use crate::memory::{
    VisibilitySet, MNEMO_META_EPISTEMIC, MNEMO_META_KEY, MNEMO_META_KIND, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_SUPERSEDED_BY, MNEMO_META_UPDATED_AT,
};
use crate::redact;
use crate::store::Mnemo;

/// Output format for [`render`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderFormat {
    /// GitHub-Flavored Markdown table.
    Markdown,
    /// RFC-4180 CSV with unconditional OWASP formula-injection neutralization.
    Csv,
}

impl RenderFormat {
    /// Parse `"markdown"` / `"md"` or `"csv"`.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Ok(Self::Markdown),
            "csv" => Ok(Self::Csv),
            other => Err(MnemoError::Invalid(format!(
                "render: unknown format '{other}'; expected markdown or csv"
            ))),
        }
    }
}

/// Fixed column identifier for [`render`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderColumn {
    /// `_mnemo.key` (or record ULID if unkeyed).
    Key,
    /// `_mnemo.epistemic` (`fact`, `hypothesis`, `unconfirmed`).
    Epistemic,
    /// Sanitized memory content.
    Content,
    /// Semicolon-separated sanitized `_mnemo.refs`.
    Refs,
    /// Last updated unix timestamp (`_mnemo.updated_at` or `created_at`, UTC ISO-8601 date).
    UpdatedAt,
    /// Optional `_mnemo.pin_scope`.
    PinScope,
    /// Record ULID.
    Id,
    /// `MemoryType` (`semantic`, `episodic`, `procedural`, `working`).
    Type,
}

impl RenderColumn {
    /// Default column projection (`key,epistemic,content,refs,updated_at`).
    pub const DEFAULT_COLUMNS: &'static [Self] = &[
        Self::Key,
        Self::Epistemic,
        Self::Content,
        Self::Refs,
        Self::UpdatedAt,
    ];

    /// Parse a single column name (case-insensitive).
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "key" => Ok(Self::Key),
            "epistemic" => Ok(Self::Epistemic),
            "content" => Ok(Self::Content),
            "refs" => Ok(Self::Refs),
            "updated_at" | "updated" => Ok(Self::UpdatedAt),
            "pin_scope" | "scope" => Ok(Self::PinScope),
            "id" => Ok(Self::Id),
            "type" => Ok(Self::Type),
            other => Err(MnemoError::Invalid(format!(
                "render: unknown column '{other}'; expected one of key, epistemic, content, refs, updated_at, pin_scope, id, type"
            ))),
        }
    }

    /// Parse a comma-separated list of column names.
    pub fn parse_list(csv: &str) -> Result<Vec<Self>> {
        let mut cols = Vec::new();
        for part in csv.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            cols.push(Self::parse(trimmed)?);
        }
        if cols.is_empty() {
            return Err(MnemoError::Invalid(
                "render: --columns must name at least one column".into(),
            ));
        }
        Ok(cols)
    }

    /// Canonical column header label.
    pub fn header(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Epistemic => "epistemic",
            Self::Content => "content",
            Self::Refs => "refs",
            Self::UpdatedAt => "updated_at",
            Self::PinScope => "pin_scope",
            Self::Id => "id",
            Self::Type => "type",
        }
    }
}

/// Which live public/team memories [`render`] selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderFilter {
    /// Select live keyed facts whose `_mnemo.key` starts with `prefix`.
    Prefix(String),
    /// Select live pinned facts (`_mnemo.pinned = true`), optionally filtered by `_mnemo.pin_scope`.
    Pinned {
        /// Optional pin scope filter.
        scope: Option<String>,
    },
}

/// Options for [`render`].
#[derive(Clone, Debug)]
pub struct RenderOptions {
    /// Selection filter (`--prefix` or `--pinned [--scope]`).
    pub filter: RenderFilter,
    /// Ordered column projection (defaults to [`RenderColumn::DEFAULT_COLUMNS`]).
    pub columns: Vec<RenderColumn>,
    /// Output format (`Markdown` or `Csv`).
    pub format: RenderFormat,
}

/// Output of [`render`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RenderResult {
    /// Number of projected rows (excluding header).
    pub rows: usize,
    /// Deterministic formatted Markdown table or RFC-4180 CSV text.
    pub output: String,
}

/// Unconditional OWASP CSV formula-injection neutralization + RFC-4180 quoting
/// (`REV-036.3`).
///
/// If either the raw string or the leading-whitespace-trimmed string starts
/// with `=`, `+`, `-`, `@`, `\t`, or `\r`, prefixes a single quote (`'`) and
/// wraps the result in RFC-4180 double quotes.
pub fn csv_escape_cell(raw: &str) -> String {
    let starts_formula = |s: &str| {
        s.bytes()
            .next()
            .is_some_and(|b| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r'))
    };
    let trimmed = raw.trim_start_matches([' ', '\t', '\r', '\n']);
    if starts_formula(raw) || starts_formula(trimmed) {
        let neutralized = format!("'{raw}");
        return format!("\"{}\"", neutralized.replace('"', "\"\""));
    }
    if raw.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", raw.replace('"', "\"\""))
    } else {
        raw.to_string()
    }
}

/// Safe GFM Markdown table cell escaping (`\`, `|`, CR/LF).
pub fn markdown_escape_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("<br>");
            }
            '\n' => out.push_str("<br>"),
            other => out.push(other),
        }
    }
    out
}

/// Render matching live memories deterministically into Markdown or CSV.
///
/// Strictly read-only, enforcing `VisibilitySet::DEFAULT` and applying
/// [`redact::sanitize_for_share`] to every emitted field.
pub fn render(db: &mut Mnemo, opts: &RenderOptions) -> Result<RenderResult> {
    let cols = if opts.columns.is_empty() {
        RenderColumn::DEFAULT_COLUMNS.to_vec()
    } else {
        opts.columns.clone()
    };
    match &opts.filter {
        RenderFilter::Prefix(p) if p.trim().is_empty() => {
            return Err(MnemoError::Invalid(
                "render: --prefix must not be empty".into(),
            ));
        }
        RenderFilter::Pinned { scope: Some(s) } if s.trim().is_empty() => {
            return Err(MnemoError::Invalid(
                "render: --scope must not be empty".into(),
            ));
        }
        _ => {}
    }

    let now = crate::memory::now_secs();
    let vis = VisibilitySet::DEFAULT;
    // RB-028.4: also apply active `policy.privacy` PII and custom-pattern
    // redaction alongside `redact::sanitize_for_share` so pre-policy memories
    // cannot leak PII/custom patterns through `mnemo render`.
    let active_pol = db.privacy_policy()?;
    let redact_pol = crate::PrivacyPolicy {
        secrets: if active_pol.secrets != crate::PolicyMode::Off {
            crate::PolicyMode::Redact
        } else {
            crate::PolicyMode::Off
        },
        pii: if active_pol.pii != crate::PolicyMode::Off {
            crate::PolicyMode::Redact
        } else {
            crate::PolicyMode::Off
        },
        custom_mode: if active_pol.custom_mode != crate::PolicyMode::Off {
            crate::PolicyMode::Redact
        } else {
            crate::PolicyMode::Off
        },
        custom_patterns: active_pol.custom_patterns,
        ignore: Vec::new(),
        protect_read_only: Vec::new(),
    };
    let sanitize_cell = |s: &str| -> String {
        let base = redact::sanitize_for_share(s);
        if redact_pol.has_text_rules() {
            redact_pol.evaluate_text(&base).text
        } else {
            base
        }
    };
    let mems = db.memories()?;

    struct Row {
        sort_scope: String,
        sort_key: String,
        sort_id: Ulid,
        id: String,
        key: String,
        epistemic: String,
        content: String,
        refs: String,
        updated_at: String,
        pin_scope: String,
        mem_type: String,
    }

    let mut rows: Vec<Row> = Vec::new();
    for m in mems {
        if m.is_expired(now)
            || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
            || m.metadata.contains_key(MNEMO_META_KIND)
            || m.metadata
                .get("topic")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("manifest"))
            || !vis.shows(&m)
        {
            continue;
        }
        let key_opt = m
            .metadata
            .get(MNEMO_META_KEY)
            .and_then(Value::as_str)
            .map(str::to_string);
        let pin_scope_opt = m
            .metadata
            .get(MNEMO_META_PIN_SCOPE)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let keep = match &opts.filter {
            RenderFilter::Prefix(pref) => key_opt
                .as_deref()
                .is_some_and(|k| k.starts_with(pref.as_str())),
            RenderFilter::Pinned { scope } => {
                m.metadata.get(MNEMO_META_PINNED) == Some(&Value::Bool(true))
                    && match scope.as_deref() {
                        Some(want) => pin_scope_opt.as_deref() == Some(want.trim()),
                        None => true,
                    }
            }
        };
        if !keep {
            continue;
        }

        let refs_joined = m
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(&sanitize_cell)
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        let updated_ts = m
            .metadata
            .get(MNEMO_META_UPDATED_AT)
            .and_then(Value::as_i64)
            .unwrap_or(m.created_at);
        let updated_at = crate::store::format_unix_date(updated_ts);
        let epistemic = m
            .metadata
            .get(MNEMO_META_EPISTEMIC)
            .and_then(Value::as_str)
            .unwrap_or("unconfirmed")
            .to_string();
        let raw_key = key_opt.clone().unwrap_or_else(|| m.id.to_string());

        rows.push(Row {
            sort_scope: pin_scope_opt.clone().unwrap_or_default(),
            sort_key: key_opt.unwrap_or_default(),
            sort_id: m.id,
            id: m.id.to_string(),
            key: sanitize_cell(&raw_key),
            epistemic,
            content: sanitize_cell(&m.content),
            refs: refs_joined,
            updated_at,
            pin_scope: pin_scope_opt
                .as_deref()
                .map(&sanitize_cell)
                .unwrap_or_default(),
            mem_type: m.memory_type.as_str().to_string(),
        });
    }

    // Deterministic diff-clean sort: `(pin_scope, key, id)`.
    rows.sort_by(|a, b| {
        a.sort_scope
            .cmp(&b.sort_scope)
            .then_with(|| a.sort_key.cmp(&b.sort_key))
            .then_with(|| a.sort_id.cmp(&b.sort_id))
    });

    fn cell_of(row: &Row, col: RenderColumn) -> &str {
        match col {
            RenderColumn::Key => &row.key,
            RenderColumn::Epistemic => &row.epistemic,
            RenderColumn::Content => &row.content,
            RenderColumn::Refs => &row.refs,
            RenderColumn::UpdatedAt => &row.updated_at,
            RenderColumn::PinScope => &row.pin_scope,
            RenderColumn::Id => &row.id,
            RenderColumn::Type => &row.mem_type,
        }
    }

    let mut output = String::new();
    match opts.format {
        RenderFormat::Markdown => {
            output.push('|');
            for col in &cols {
                output.push(' ');
                output.push_str(col.header());
                output.push_str(" |");
            }
            output.push('\n');
            output.push('|');
            for _ in &cols {
                output.push_str(" --- |");
            }
            output.push('\n');
            for row in &rows {
                output.push('|');
                for col in &cols {
                    output.push(' ');
                    output.push_str(&markdown_escape_cell(cell_of(row, *col)));
                    output.push_str(" |");
                }
                output.push('\n');
            }
        }
        RenderFormat::Csv => {
            let hdr: Vec<&str> = cols.iter().map(|c| c.header()).collect();
            output.push_str(&hdr.join(","));
            output.push('\n');
            for row in &rows {
                let cells: Vec<String> = cols
                    .iter()
                    .map(|c| csv_escape_cell(cell_of(row, *c)))
                    .collect();
                output.push_str(&cells.join(","));
                output.push('\n');
            }
        }
    }

    Ok(RenderResult {
        rows: rows.len(),
        output,
    })
}
