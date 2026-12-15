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

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use ulid::Ulid;

use crate::error::{MnemoError, Result};
use crate::memory::{
    EssenceScope, VisibilitySet, MNEMO_META_CONFIRMED_AT, MNEMO_META_EPISTEMIC,
    MNEMO_META_INVALID_AT, MNEMO_META_KEY, MNEMO_META_KIND, MNEMO_META_LINKS, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_SUPERSEDED_BY, MNEMO_META_UPDATED_AT,
};
use crate::provenance::{classify_memory, EpistemicState};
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

// --- v0.30.0 (`REV-041.3`, `REV-042.3`): Obsidian + GitHub Markdown Wiki Mirror ----

/// The 5 owned Markdown filenames emitted on every [`render_wiki`] call.
pub const WIKI_FILENAMES: [&str; 5] = [
    "index.md",
    "decisions.md",
    "dead-ends.md",
    "invariants.md",
    "hypotheses.md",
];

/// Summary counts returned by [`render_wiki`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WikiCounts {
    /// Confirmed `[Fact]` decisions in `decisions.md` (excluding `dead_end.*` / `lesson.*`).
    pub decisions: usize,
    /// Live `dead_end.*` records in `dead-ends.md`.
    pub dead_ends: usize,
    /// Live `lesson.*` records in `dead-ends.md`.
    pub lessons: usize,
    /// Live pinned invariants in `invariants.md`.
    pub invariants: usize,
    /// Live `[Hypothesis]` review queue items in `hypotheses.md`.
    pub hypotheses: usize,
    /// Total live public/team memories inspected.
    pub total_live: usize,
}

/// Output of [`render_wiki`]: all 5 owned Markdown files plus section counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WikiRenderResult {
    /// Deterministic `{filename -> markdown}` map containing all 5 owned files.
    pub files: BTreeMap<String, String>,
    /// Per-section counts.
    pub counts: WikiCounts,
}

fn wiki_frontmatter(title: &str, section_tag: &str) -> String {
    format!(
        "---\ntitle: \"{title}\"\ngenerated_by: emnemo\ntags:\n  - emnemo\n  - {section_tag}\n---\n\
         <!-- Generated by emnemo (mnemo render --wiki). Re-runs overwrite this file. -->\n\n"
    )
}

fn sanitize_single_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Project a brain deterministically into 5 interlinked, Obsidian- and
/// GitHub-compatible Markdown wiki files (`index.md`, `decisions.md`,
/// `dead-ends.md`, `invariants.md`, `hypotheses.md`).
///
/// Guarantees (`REV-042.3`):
/// - Strictly read-only (`VisibilitySet::DEFAULT`, omitting all `private`
///   visibility records and unverified `SECURITY` findings).
/// - Applies `redact::sanitize_for_share` + active `PrivacyPolicy` PII/secret
///   redaction to every emitted string.
/// - Uses standard relative Markdown links (`[Decisions](./decisions.md)`) —
///   NEVER bare `[[wikilinks]]`.
/// - Emits minimal timestamp-free YAML frontmatter (NEVER wall-clock
///   `generated_at`), deterministically sorted so unchanged brains produce a
///   0-line `git diff`.
pub fn render_wiki(db: &mut Mnemo) -> Result<WikiRenderResult> {
    let now = crate::memory::now_secs();
    let vis = VisibilitySet::DEFAULT;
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
    let sanitize = |s: &str| -> String {
        let base = redact::sanitize_for_share(s);
        if redact_pol.has_text_rules() {
            redact_pol.evaluate_text(&base).text
        } else {
            base
        }
    };

    struct WikiItem {
        key: String,
        raw_key: Option<String>,
        id: Ulid,
        badge: String,
        is_fact: bool,
        is_hypothesis: bool,
        is_dead_end: bool,
        is_lesson: bool,
        is_pinned: bool,
        pin_scope: String,
        date: String,
        refs: Vec<String>,
        links: Vec<String>,
        content: String,
    }

    let mems = db.memories()?;
    let mut items: Vec<WikiItem> = Vec::new();
    for m in mems {
        if m.is_expired(now)
            || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
            || m.metadata.contains_key(MNEMO_META_INVALID_AT)
            || m.metadata.contains_key(MNEMO_META_KIND)
            || m.metadata
                .get("topic")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("manifest"))
            || !vis.shows(&m)
        {
            continue;
        }
        let raw_key = m
            .metadata
            .get(MNEMO_META_KEY)
            .and_then(Value::as_str)
            .map(str::to_string);
        let display_key = sanitize(raw_key.as_deref().unwrap_or(&m.id.to_string()));
        let state = classify_memory(&m, now, &[]);
        let is_fact = matches!(state, EpistemicState::Fact { .. });
        let is_hypothesis = matches!(state, EpistemicState::Hypothesis);
        let badge = if is_fact {
            "[Fact]".to_string()
        } else if is_hypothesis {
            "[Hypothesis]".to_string()
        } else {
            state.badge()
        };

        let is_dead_end = raw_key
            .as_deref()
            .is_some_and(|k| k.starts_with("dead_end."));
        let is_lesson = raw_key.as_deref().is_some_and(|k| k.starts_with("lesson."));
        let is_pinned = m.metadata.get(MNEMO_META_PINNED) == Some(&Value::Bool(true));
        let pin_scope = m
            .metadata
            .get(MNEMO_META_PIN_SCOPE)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(&sanitize)
            .unwrap_or_else(|| "general".to_string());

        let date_ts = m
            .metadata
            .get(MNEMO_META_CONFIRMED_AT)
            .and_then(Value::as_i64)
            .or_else(|| {
                m.metadata
                    .get(MNEMO_META_UPDATED_AT)
                    .and_then(Value::as_i64)
            })
            .unwrap_or(m.created_at);
        let date = crate::store::format_unix_date(date_ts);

        let refs = m
            .metadata
            .get(MNEMO_META_REFS)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(&sanitize)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let links = m
            .metadata
            .get(MNEMO_META_LINKS)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(&sanitize)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        items.push(WikiItem {
            key: display_key,
            raw_key,
            id: m.id,
            badge,
            is_fact,
            is_hypothesis,
            is_dead_end,
            is_lesson,
            is_pinned,
            pin_scope,
            date,
            refs,
            links,
            content: sanitize(&m.content),
        });
    }

    let total_live = items.len();

    // 1. `decisions.md`: live confirmed `[Fact]` records EXCLUDING `dead_end.*` & `lesson.*`.
    let mut decisions: Vec<&WikiItem> = items
        .iter()
        .filter(|i| i.is_fact && !i.is_dead_end && !i.is_lesson)
        .collect();
    decisions.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));

    // 2. `dead-ends.md`: all live `dead_end.*` and `lesson.*` records (`[Fact]` first, then `[Hypothesis]`).
    let mut dead_ends_and_lessons: Vec<&WikiItem> = items
        .iter()
        .filter(|i| i.is_dead_end || i.is_lesson)
        .collect();
    dead_ends_and_lessons.sort_by(|a, b| {
        b.is_fact
            .cmp(&a.is_fact)
            .then_with(|| b.is_dead_end.cmp(&a.is_dead_end))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.id.cmp(&b.id))
    });
    let dead_ends_count = dead_ends_and_lessons
        .iter()
        .filter(|i| i.is_dead_end)
        .count();
    let lessons_count = dead_ends_and_lessons.iter().filter(|i| i.is_lesson).count();

    // 3. `invariants.md`: all live `--pin` records grouped by `--pin-scope`.
    let mut invariants_by_scope: BTreeMap<String, Vec<&WikiItem>> = BTreeMap::new();
    let mut invariants_count = 0usize;
    for item in items.iter().filter(|i| i.is_pinned) {
        invariants_count += 1;
        invariants_by_scope
            .entry(item.pin_scope.clone())
            .or_default()
            .push(item);
    }
    for group in invariants_by_scope.values_mut() {
        group.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));
    }

    // 4. `hypotheses.md`: unified review queue of ALL live `[Hypothesis]` records.
    let mut hypotheses: Vec<&WikiItem> = items.iter().filter(|i| i.is_hypothesis).collect();
    hypotheses.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));

    let counts = WikiCounts {
        decisions: decisions.len(),
        dead_ends: dead_ends_count,
        lessons: lessons_count,
        invariants: invariants_count,
        hypotheses: hypotheses.len(),
        total_live,
    };

    let render_meta_line = |item: &WikiItem| -> String {
        let mut parts = vec![format!("**{}**", item.badge), format!("`{}`", item.date)];
        if !item.refs.is_empty() {
            let formatted: Vec<String> = item.refs.iter().map(|r| format!("`{r}`")).collect();
            parts.push(format!("refs: {}", formatted.join(", ")));
        }
        if !item.links.is_empty() {
            let formatted: Vec<String> = item.links.iter().map(|l| format!("`{l}`")).collect();
            parts.push(format!("links: {}", formatted.join(", ")));
        }
        parts.join(" · ")
    };

    // Build `decisions.md`
    let mut decisions_md = wiki_frontmatter("Decisions", "decisions");
    decisions_md.push_str("# Decisions\n\n");
    decisions_md.push_str(
        "Back to [Index](./index.md) · See also [Dead Ends & Lessons](./dead-ends.md), \
         [Pinned Invariants](./invariants.md), and [Open Hypotheses](./hypotheses.md).\n\n",
    );
    if decisions.is_empty() {
        decisions_md.push_str("_No confirmed decisions yet._\n");
    } else {
        for item in &decisions {
            decisions_md.push_str(&format!("## `{}`\n\n", item.key));
            decisions_md.push_str(&format!("{}\n\n", render_meta_line(item)));
            decisions_md.push_str(&format!("{}\n\n", item.content.trim()));
        }
    }

    // Build `dead-ends.md`
    let mut dead_ends_md = wiki_frontmatter("Dead Ends & Lessons", "dead-ends");
    dead_ends_md.push_str("# Dead Ends & Lessons\n\n");
    dead_ends_md.push_str(
        "Back to [Index](./index.md) · See also [Decisions](./decisions.md) and \
         [Open Hypotheses](./hypotheses.md).\n\n",
    );
    if dead_ends_and_lessons.is_empty() {
        dead_ends_md.push_str("_No recorded dead ends or lessons yet._\n");
    } else {
        for item in &dead_ends_and_lessons {
            dead_ends_md.push_str(&format!("## `{}`\n\n", item.key));
            dead_ends_md.push_str(&format!("{}\n\n", render_meta_line(item)));
            dead_ends_md.push_str(&format!("{}\n\n", item.content.trim()));
        }
    }

    // Build `invariants.md`
    let mut invariants_md = wiki_frontmatter("Pinned Invariants", "invariants");
    invariants_md.push_str("# Pinned Invariants\n\n");
    invariants_md.push_str(
        "Back to [Index](./index.md) · See also [Decisions](./decisions.md) and \
         [Dead Ends & Lessons](./dead-ends.md).\n\n",
    );
    if invariants_by_scope.is_empty() {
        invariants_md.push_str("_No pinned invariants yet._\n");
    } else {
        for (scope, group) in &invariants_by_scope {
            invariants_md.push_str(&format!("## Scope: `{scope}`\n\n"));
            for item in group {
                invariants_md.push_str(&format!(
                    "- **{}** `{}` ({}): {}\n",
                    item.badge,
                    item.key,
                    item.date,
                    sanitize_single_line(&item.content)
                ));
                if !item.refs.is_empty() {
                    let formatted: Vec<String> =
                        item.refs.iter().map(|r| format!("`{r}`")).collect();
                    invariants_md.push_str(&format!("  - refs: {}\n", formatted.join(", ")));
                }
            }
            invariants_md.push('\n');
        }
    }

    // Build `hypotheses.md`
    let mut hypotheses_md = wiki_frontmatter("Open Hypotheses", "hypotheses");
    hypotheses_md.push_str("# Open Hypotheses\n\n");
    hypotheses_md.push_str(
        "Back to [Index](./index.md) · Review staged hypotheses below and confirm keepers into \
         [Decisions](./decisions.md) or [Dead Ends & Lessons](./dead-ends.md).\n\n",
    );
    if hypotheses.is_empty() {
        hypotheses_md.push_str("_No open hypotheses._\n");
    } else {
        for item in &hypotheses {
            let confirm_target = item
                .raw_key
                .as_deref()
                .map(&sanitize)
                .unwrap_or_else(|| item.id.to_string());
            hypotheses_md.push_str(&format!("## `{}`\n\n", item.key));
            let mut meta = render_meta_line(item);
            if item.is_dead_end || item.is_lesson {
                meta.push_str(" · _(also in [Dead Ends & Lessons](./dead-ends.md))_");
            }
            hypotheses_md.push_str(&format!("{meta}\n\n"));
            hypotheses_md.push_str(&format!("{}\n\n", item.content.trim()));
            hypotheses_md.push_str(&format!(
                "Confirm keeper: `mnemo confirm {confirm_target}`\n\n"
            ));
        }
    }

    // Build `index.md` (with optional sanitized project essence summary).
    let mut index_md = wiki_frontmatter("Project Memory Wiki", "index");
    index_md.push_str("# Project Memory Wiki\n\n");
    index_md.push_str("## Navigation\n\n");
    index_md.push_str(&format!(
        "- [Decisions](./decisions.md) — {} confirmed decision(s)\n",
        counts.decisions
    ));
    index_md.push_str(&format!(
        "- [Dead Ends & Lessons](./dead-ends.md) — {} dead end(s), {} lesson(s)\n",
        counts.dead_ends, counts.lessons
    ));
    index_md.push_str(&format!(
        "- [Pinned Invariants](./invariants.md) — {} pinned invariant(s)\n",
        counts.invariants
    ));
    index_md.push_str(&format!(
        "- [Open Hypotheses](./hypotheses.md) — {} open hypothesis item(s) awaiting review\n\n",
        counts.hypotheses
    ));
    index_md.push_str(&format!(
        "_Total live public/team memories scanned: {}._\n",
        counts.total_live
    ));

    if let Ok(essence_raw) = db.essence_render(EssenceScope::Project, 4096, false, false) {
        let essence_clean = sanitize(essence_raw.trim());
        // Include only when the project essence actually holds live entries.
        let has_essence_body = essence_clean.lines().any(|l| {
            let t = l.trim();
            t.starts_with("- ") || t.starts_with("* ")
        });
        if has_essence_body {
            index_md.push_str("\n## Project Essence\n\n");
            index_md.push_str(&essence_clean);
            index_md.push('\n');
        }
    }

    let mut files = BTreeMap::new();
    files.insert("index.md".to_string(), index_md);
    files.insert("decisions.md".to_string(), decisions_md);
    files.insert("dead-ends.md".to_string(), dead_ends_md);
    files.insert("invariants.md".to_string(), invariants_md);
    files.insert("hypotheses.md".to_string(), hypotheses_md);

    Ok(WikiRenderResult { files, counts })
}
