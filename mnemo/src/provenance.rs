//! v0.26.0 (`spec.v0260` rev 2, `REV-028.1`, `REV-031.3`, `REV-031.4`):
//! 4-state epistemic provenance core (`Fact`, `Unconfirmed`, `Hypothesis`,
//! `Stale`, `Superseded`, `Unknown`) and explicit confirmation primitives
//! (`Mnemo::confirm_memory`, `Mnemo::confirm_from_commit`).
//!
//! Zero file-format bump (stays v9): all epistemic state lives in reserved
//! `_mnemo.*` metadata keys (`_mnemo.epistemic`, `_mnemo.confirmed_at`,
//! `_mnemo.confirmed_by`, `_mnemo.confirmed_via`).

use std::collections::HashSet;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::error::{MnemoError, Result};
use crate::guide;
use crate::memory::{
    date_of, stale_since, Memory, MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY,
    MNEMO_META_EPISTEMIC, MNEMO_META_INVALID_AT, MNEMO_META_KIND, MNEMO_META_REFS,
    MNEMO_META_SOURCE_THREAD, MNEMO_META_SOURCE_TURNS, MNEMO_META_SUPERSEDED_BY,
};

/// Minimum hybrid recall score required for a semantic/lexical match in
/// [`crate::Mnemo::why`] (`REV-031.4`: never pad empty targets with `< 0.55`
/// semantic neighbors).
pub const WHY_CONFIDENCE_THRESHOLD: f32 = 0.55;

/// Default byte budget for [`crate::Mnemo::why`] rendering.
pub const DEFAULT_WHY_BUDGET_BYTES: usize = 6144;

/// Default byte budget for [`crate::Mnemo::brief`] rendering.
pub const DEFAULT_BRIEF_BUDGET_BYTES: usize = 8192;

/// Deterministic epistemic classification of a memory record (`REV-031.3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum EpistemicState {
    /// Explicitly confirmed live fact (`_mnemo.confirmed_at` present, not
    /// superseded, not expired/drifted).
    Fact {
        /// Artifact or turn sources (`_mnemo.refs` and/or `_mnemo.source_turns`).
        sources: Vec<String>,
        /// Actor who confirmed this fact (`_mnemo.confirmed_by`), if recorded.
        confirmed_by: Option<String>,
        /// Unix timestamp (seconds) when this fact was confirmed.
        confirmed_at: i64,
    },
    /// Live pre-v0.26.0 or explicit `remember` record lacking both
    /// `_mnemo.epistemic` and `_mnemo.confirmed_at` (rendered neutrally so
    /// legacy `decision.*` facts are never mislabeled as tentative hypotheses).
    Unconfirmed,
    /// Unconfirmed record explicitly marked `_mnemo.epistemic == "hypothesis"`
    /// or auto-consolidated without confirmation.
    Hypothesis,
    /// Live record whose TTL expired, passed `review_by`, or whose anchored
    /// local repository `--ref` drifted or was deleted.
    Stale {
        /// Human-readable staleness/drift reasons.
        reasons: Vec<String>,
    },
    /// Record replaced by a newer keyed version (`_mnemo.superseded_by` or
    /// `_mnemo.invalid_at` set).
    Superseded {
        /// ULID of the superseding record, when present.
        by: Option<String>,
    },
    /// First-class evidence-gap state when no confirmed `[Fact]` matches a
    /// provenance query (`why` / `brief`).
    Unknown,
}

impl EpistemicState {
    /// Machine-readable lowercase label (`"fact"`, `"unconfirmed"`,
    /// `"hypothesis"`, `"stale"`, `"superseded"`, `"unknown"`).
    pub fn label(&self) -> &'static str {
        match self {
            EpistemicState::Fact { .. } => "fact",
            EpistemicState::Unconfirmed => "unconfirmed",
            EpistemicState::Hypothesis => "hypothesis",
            EpistemicState::Stale { .. } => "stale",
            EpistemicState::Superseded { .. } => "superseded",
            EpistemicState::Unknown => "unknown",
        }
    }

    /// `true` iff this record is a live, active, confirmed `[Fact]`.
    pub fn is_confirmed_fact(&self) -> bool {
        matches!(self, EpistemicState::Fact { .. })
    }

    /// Render the canonical bracketed epistemic badge (`REV-031.3`):
    /// - Confirmed fact with refs/source_turns: `[Fact | <sources>]`
    /// - Confirmed policy/business fact without external artifact ref:
    ///   `[Fact · confirmed by <actor>]` (or `[Fact · confirmed]` if actor absent)
    /// - Legacy / unconfirmed remember: `[Unconfirmed]`
    /// - Explicit hypothesis / unconfirmed auto-consolidated: `[Hypothesis]`
    /// - Ref-drifted or expired: `[Stale | drifted]`
    /// - Superseded: `[Superseded]`
    /// - Evidence gap: `[Unknown]`
    pub fn badge(&self) -> String {
        match self {
            EpistemicState::Fact {
                sources,
                confirmed_by,
                ..
            } => {
                if !sources.is_empty() {
                    format!("[Fact | {}]", sources.join(", "))
                } else if let Some(actor) = confirmed_by.as_deref().filter(|s| !s.is_empty()) {
                    format!("[Fact · confirmed by {actor}]")
                } else {
                    "[Fact · confirmed]".to_string()
                }
            }
            EpistemicState::Unconfirmed => "[Unconfirmed]".to_string(),
            EpistemicState::Hypothesis => "[Hypothesis]".to_string(),
            EpistemicState::Stale { .. } => "[Stale | drifted]".to_string(),
            EpistemicState::Superseded { .. } => "[Superseded]".to_string(),
            EpistemicState::Unknown => "[Unknown]".to_string(),
        }
    }
}

/// Options for [`crate::Mnemo::confirm_memory`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ConfirmOpts {
    /// Additional artifact refs to attach (deduped against existing `_mnemo.refs`).
    pub refs: Vec<String>,
    /// Actor confirming the record (`_mnemo.confirmed_by`). Falls back to the
    /// handle's `author` or `"user"` when `None`.
    pub confirmed_by: Option<String>,
    /// Confirmation channel (`"cli"`, `"mcp"`, `"inspect"`, or `"git-commit"`).
    /// Defaults to `"cli"` if empty.
    pub confirmed_via: String,
}

impl ConfirmOpts {
    /// Construct default confirmation options for the given channel (`"cli"`,
    /// `"mcp"`, `"inspect"`, or `"git-commit"`).
    pub fn via(channel: impl Into<String>) -> Self {
        Self {
            refs: Vec::new(),
            confirmed_by: None,
            confirmed_via: channel.into(),
        }
    }

    /// Attach additional artifact refs (`file:...`, `git:...`, `pr:...`, etc.).
    pub fn refs(mut self, refs: Vec<String>) -> Self {
        self.refs = refs;
        self
    }

    /// Record the confirming actor (`_mnemo.confirmed_by`).
    pub fn by(mut self, actor: impl Into<String>) -> Self {
        let trimmed = actor.into().trim().to_string();
        if !trimmed.is_empty() {
            self.confirmed_by = Some(trimmed);
        }
        self
    }
}

/// Extract ordered, deduplicated source citations (`_mnemo.refs` +
/// `_mnemo.source_turns`) from a memory's metadata.
pub fn extract_sources(m: &Memory) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = m.metadata.get(MNEMO_META_REFS).and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(s.to_string()) {
                    out.push(s.to_string());
                }
            }
        }
    }
    if let Some(turns) = m
        .metadata
        .get(MNEMO_META_SOURCE_TURNS)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let citation = match m
            .metadata
            .get(MNEMO_META_SOURCE_THREAD)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(thread) => format!("thread:{thread}#{turns}"),
            None => format!("turns:{turns}"),
        };
        if seen.insert(citation.clone()) {
            out.push(citation);
        }
    }
    out
}

/// Deterministic epistemic classifier (`REV-031.3`).
///
/// Precedence:
/// 1. `Superseded` if `_mnemo.superseded_by` or `_mnemo.invalid_at` is set.
/// 2. `Stale` if TTL expired, past `_mnemo.review_by`, or `drifted_reasons` is non-empty.
/// 3. `Fact` if `_mnemo.confirmed_at` is present.
/// 4. `Hypothesis` ONLY if `_mnemo.epistemic == "hypothesis"` or the record was
///    auto-consolidated without confirmation.
/// 5. `Unconfirmed` otherwise (preserving legacy pre-v0.26.0 records neutrally).
pub fn classify_memory(m: &Memory, now: i64, drifted_reasons: &[String]) -> EpistemicState {
    if m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
        || m.metadata.contains_key(MNEMO_META_INVALID_AT)
    {
        let by = m
            .metadata
            .get(MNEMO_META_SUPERSEDED_BY)
            .and_then(Value::as_str)
            .map(String::from);
        return EpistemicState::Superseded { by };
    }

    let mut reasons = Vec::new();
    if m.is_expired(now) {
        reasons.push("ttl expired".to_string());
    }
    if stale_since(m, now).is_some() {
        reasons.push("past review_by".to_string());
    }
    for r in drifted_reasons {
        if !r.trim().is_empty() && !reasons.contains(r) {
            reasons.push(r.clone());
        }
    }
    if !reasons.is_empty() {
        return EpistemicState::Stale { reasons };
    }

    if let Some(confirmed_at) = m
        .metadata
        .get(MNEMO_META_CONFIRMED_AT)
        .and_then(Value::as_i64)
    {
        let sources = extract_sources(m);
        let confirmed_by = m
            .metadata
            .get(MNEMO_META_CONFIRMED_BY)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        return EpistemicState::Fact {
            sources,
            confirmed_by,
            confirmed_at,
        };
    }

    let explicit_hypothesis = m
        .metadata
        .get(MNEMO_META_EPISTEMIC)
        .and_then(Value::as_str)
        .is_some_and(|v| v.eq_ignore_ascii_case("hypothesis"));
    let auto_consolidated = m
        .metadata
        .get("_mnemo.auto_consolidated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || m.metadata
            .get("origin")
            .and_then(Value::as_str)
            .is_some_and(|v| v.eq_ignore_ascii_case("consolidate"));
    if explicit_hypothesis || auto_consolidated {
        return EpistemicState::Hypothesis;
    }

    EpistemicState::Unconfirmed
}

/// `true` iff `m` is a live non-system fact record classified as an active
/// confirmed [`EpistemicState::Fact`] (no repo-drift check).
pub fn is_confirmed_active(m: &Memory, now: i64) -> bool {
    if m.metadata.contains_key(MNEMO_META_KIND) {
        return false;
    }
    classify_memory(m, now, &[]).is_confirmed_fact()
}

/// Format the actionable 1-line hint when `recall --confirmed` returns 0 hits
/// while `unconfirmed_count > 0` live unconfirmed facts exist (`REV-031.3`).
pub fn confirmed_empty_hint(unconfirmed_count: usize) -> Option<String> {
    if unconfirmed_count == 0 {
        None
    } else {
        Some(format!(
            "0 confirmed facts; {unconfirmed_count} unconfirmed records exist -- run mnemo confirm <id|key>"
        ))
    }
}

/// Activity summary used by capture-on-finish nudges (`REV-030.1`, `REV-031.4`):
/// counts non-marker turns and checks whether any fact/decision was recorded
/// since a baseline timestamp or referencing a task slug.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ConsolidationActivity {
    /// Latest `created_at` / `_mnemo.updated_at` across live non-system facts (0 if none).
    pub last_fact_ts: i64,
    /// Number of live non-marker turns written strictly after the baseline timestamp
    /// (`since_ts`, or `last_fact_ts` when `since_ts` is `None`).
    pub non_marker_turns_since: usize,
    /// `true` if any live non-system fact was written at/after `since_ts` or
    /// references `task_slug` (via `_mnemo.refs` or key `report.<slug>`).
    pub has_decision_since: bool,
}

/// Parse explicit `Mnemo-Ref: <key|id>` trailers from a git commit message
/// (`REV-031.4`: strictly opt-in; never infers records from diff paths).
pub fn parse_commit_trailers(commit_message: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in commit_message.lines() {
        let trimmed = line.trim();
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("Mnemo-Ref") {
            continue;
        }
        for part in val.split(',') {
            let target = part.trim();
            if !target.is_empty() && seen.insert(target.to_string()) {
                out.push(target.to_string());
            }
        }
    }
    out
}

/// Options for [`crate::Mnemo::why`] and [`crate::BrainSet::why`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WhyOptions {
    /// Reference (`file:src/auth.rs`, `src/auth.rs`, `git:<sha>`, `pr:42`,
    /// `doc:spec`, `ticket:ENG-1`, key, ULID) or natural-language query.
    pub target: String,
    /// Optional point-in-time upper bound (unix seconds, inclusive).
    pub as_of: Option<i64>,
    /// Optional `[start, end]` date/time window (unix seconds, inclusive).
    pub between: Option<(i64, i64)>,
    /// Byte budget for rendered text/Markdown output (default: 6144).
    pub budget_bytes: usize,
    /// Optional repository working directory for local file SHA-256 matching
    /// and git-ref drift detection.
    pub workdir: Option<PathBuf>,
    /// Optional source brain filter (`"primary"`, `"all"`, or an attached alias)
    /// for federated [`crate::BrainSet::why`] / MCP `why` (`RB-026.3`).
    pub brain: Option<String>,
    /// Optional strict agent filter (`spec.v0311`): when `Some(aid)` (trimmed
    /// non-empty), restricts all provenance stages (direct ULID/key/ref/SHA-256
    /// lookup, Stage-2 recall fallback, supersession/link walking, related tasks,
    /// related findings, and open essence questions) to records owned by `aid`.
    pub agent_id: Option<String>,
}

impl WhyOptions {
    /// Construct default `why` options for `target`.
    pub fn new(target: impl Into<String>) -> Self {
        Self {
            target: target.into(),
            as_of: None,
            between: None,
            budget_bytes: DEFAULT_WHY_BUDGET_BYTES,
            workdir: None,
            brain: None,
            agent_id: None,
        }
    }

    /// Restrict lineage to records existing at or before `ts` (unix seconds).
    pub fn as_of(mut self, ts: i64) -> Self {
        self.as_of = Some(ts);
        self
    }

    /// Restrict lineage to records within `[start, end]` (unix seconds).
    pub fn between(mut self, start: i64, end: i64) -> Self {
        self.between = Some((start, end));
        self
    }

    /// Set the byte budget for rendered output.
    pub fn budget(mut self, bytes: usize) -> Self {
        self.budget_bytes = bytes.max(256);
        self
    }

    /// Set the repository working directory for local SHA-256 and ref-drift checks.
    pub fn workdir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workdir = Some(dir.into());
        self
    }

    /// Filter federated `why` queries to a specific brain (`"primary"`, `"all"`,
    /// or an attached brain alias).
    pub fn brain(mut self, alias: impl Into<String>) -> Self {
        self.brain = Some(alias.into());
        self
    }

    /// Restrict provenance results strictly to records belonging to `id`
    /// (`spec.v0311`, `RB-032.2`). Empty or whitespace-only values are
    /// preserved so [`crate::Mnemo::why`] and [`crate::BrainSet::why`] fail
    /// closed with [`MnemoError::Invalid`] rather than silently widening to
    /// unscoped brain-wide provenance (`None` is the sole unscoped option).
    pub fn agent_id(mut self, id: impl Into<String>) -> Self {
        self.agent_id = Some(id.into());
        self
    }
}

/// One provenance entry in a [`WhyReport`] or [`BriefReport`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct WhyEntry {
    /// Memory ULID string.
    pub id: String,
    /// Keyed slot name (`_mnemo.key`), if keyed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Record content (redacted in [`BriefReport`]).
    pub content: String,
    /// Deterministic epistemic classification.
    pub epistemic: EpistemicState,
    /// Pre-formatted bracketed badge (`[Fact | ...]`, `[Unconfirmed]`, etc.).
    pub badge: String,
    /// Creation timestamp (unix seconds).
    pub created_at: i64,
    /// Last update timestamp (`_mnemo.updated_at`), if present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    /// Superseded timestamp (`_mnemo.invalid_at`), if superseded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<i64>,
    /// Artifact refs (`_mnemo.refs`).
    pub refs: Vec<String>,
    /// Linked memory ULIDs or keys (`_mnemo.links`).
    pub links: Vec<String>,
    /// How this record matched (`exact_ref`, `sha256`, `hybrid`, `lineage`, `link`, `brief`).
    pub match_reason: String,
    /// Hybrid recall score when matched via recall.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
    /// Source brain alias when returned from federated [`crate::BrainSet::why`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brain: Option<String>,
    /// Source brain attach mode (`"ro"` / `"rw"` / `"primary"`), when federated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brain_mode: Option<String>,
    /// v0.28.0 (`REV-034.1`): atomic commit event id (`_mnemo.event_id`), when committed via `commit_deltas` / `mnemo commit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// v0.28.0 (`REV-034.1`): atomic commit message (`_mnemo.commit_message`), when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<String>,
    /// v0.28.0 (`REV-034.1`): other visible keys committed under the same `event_id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coupled_keys: Vec<String>,
}

/// Related task surfaced in a [`WhyReport`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct WhyRelatedTask {
    /// Task slug.
    pub slug: String,
    /// Task title.
    pub title: String,
    /// Task status (`queued`, `active`, `blocked`, `ready`, `done`).
    pub status: String,
    /// Task refs.
    pub refs: Vec<String>,
    /// Last update timestamp (unix seconds).
    pub updated_at: i64,
}

/// Related non-private, non-unverified-SECURITY finding surfaced in a [`WhyReport`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct WhyRelatedFinding {
    /// Finding ID (`RB-025.1`, etc.).
    pub id: String,
    /// Category (`CORRECTNESS`, `PERF`, etc.).
    pub category: String,
    /// Priority (`HIGH`, `MEDIUM`, `LOW`, `IDEA`).
    pub priority: String,
    /// Status (`open`, `accepted`, `deferred`, `rejected`, `verified`).
    pub status: String,
    /// One-line finding title.
    pub title: String,
    /// Finding refs.
    pub refs: Vec<String>,
}

/// Matching open project essence question surfaced in a [`WhyReport`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct WhyOpenQuestion {
    /// Essence item ULID.
    pub id: String,
    /// Essence item content.
    pub content: String,
    /// Creation timestamp (unix seconds).
    pub created_at: i64,
}

/// Structured decision-lineage report returned by [`crate::Mnemo::why`] and
/// [`crate::BrainSet::why`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct WhyReport {
    /// Target ref or query string.
    pub target: String,
    /// Optional `--as-of` cutoff (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of: Option<i64>,
    /// Optional `--between` window `(start, end)` (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub between: Option<(i64, i64)>,
    /// Overall epistemic status (`"known"`, `"unknown_unconfirmed_only"`, or `"unknown"`).
    pub status: String,
    /// Canonical status badge (`"[Fact]"`, `"[Unknown · no confirmed Fact yet]"`, or `"[Unknown]"`).
    pub status_badge: String,
    /// Active confirmed `[Fact]` records.
    pub facts: Vec<WhyEntry>,
    /// Anchored or high-confidence `[Unconfirmed]` records.
    pub unconfirmed: Vec<WhyEntry>,
    /// Anchored or high-confidence `[Hypothesis]` records.
    pub hypotheses: Vec<WhyEntry>,
    /// Chronological `[Stale | drifted]` and `[Superseded]` lineage entries.
    pub history: Vec<WhyEntry>,
    /// Matching tasks (`VisibilitySet::DEFAULT`).
    pub related_tasks: Vec<WhyRelatedTask>,
    /// Matching non-private, non-unverified-SECURITY findings.
    pub related_findings: Vec<WhyRelatedFinding>,
    /// Matching open project essence questions.
    pub open_questions: Vec<WhyOpenQuestion>,
    /// Whether this report was produced by a federated query (attached brains
    /// present or primary unbound), requiring [`guide::FEDERATED_FRAMING`]
    /// (`RB-026.3`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub federated: bool,
    /// Degraded brain notices surfaced during federated `why` (`RB-026.3`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<String>,
    /// Whether rendered output was truncated to fit `budget_bytes`.
    pub truncated: bool,
}

impl WhyReport {
    /// Recompute `status` and `status_badge` from current `facts`,
    /// `unconfirmed`, and `hypotheses` buckets.
    pub fn refresh_status(&mut self) {
        if !self.facts.is_empty() {
            let has_primary_fact = self
                .facts
                .iter()
                .any(|e| e.brain.as_deref().is_none_or(|b| b == crate::PRIMARY_ALIAS));
            if self.federated && !has_primary_fact {
                // RB-026.3: never claim primary is "known" when primary had 0
                // confirmed facts and only external attached brains matched.
                self.status = "unknown_primary_attached_only".to_string();
                self.status_badge = "[Unknown on primary · attached Fact only]".to_string();
            } else {
                self.status = "known".to_string();
                self.status_badge = "[Fact]".to_string();
            }
        } else if !self.unconfirmed.is_empty() || !self.hypotheses.is_empty() {
            self.status = "unknown_unconfirmed_only".to_string();
            self.status_badge = "[Unknown · no confirmed Fact yet]".to_string();
        } else {
            self.status = "unknown".to_string();
            self.status_badge = "[Unknown]".to_string();
        }
    }

    /// Render a deterministic plain-text lineage view within `budget` bytes.
    pub fn render_text(&self, budget: usize) -> (String, bool) {
        self.render_inner(budget, false)
    }

    /// Render an MCP-safe lineage view framed with [`guide::FRAMING`] and
    /// [`guide::escape_brain`] within `budget` bytes.
    pub fn render_mcp(&self, budget: usize) -> (String, bool) {
        self.render_inner(budget, true)
    }

    fn render_inner(&self, budget: usize, mcp_safe: bool) -> (String, bool) {
        let cap = budget.max(256);
        let mut out = String::new();
        let mut truncated = false;
        let esc = |s: &str| -> String {
            if mcp_safe {
                guide::escape_brain(s)
            } else {
                s.to_string()
            }
        };

        let is_federated = self.federated
            || self
                .facts
                .iter()
                .chain(self.unconfirmed.iter())
                .chain(self.hypotheses.iter())
                .chain(self.history.iter())
                .any(|e| {
                    e.brain
                        .as_deref()
                        .is_some_and(|b| b != crate::PRIMARY_ALIAS)
                });

        if mcp_safe {
            out.push_str(if is_federated {
                guide::FEDERATED_FRAMING
            } else {
                guide::FRAMING
            });
            out.push('\n');
        }
        let mut header = format!("Why: {}  {}", esc(&self.target), self.status_badge);
        if let Some(ts) = self.as_of {
            header.push_str(&format!("  (as of {})", date_of(ts)));
        }
        if let Some((a, b)) = self.between {
            header.push_str(&format!("  (between {}..{})", date_of(a), date_of(b)));
        }
        header.push('\n');
        out.push_str(&header);

        let push_line = |buf: &mut String, line: &str, trunc: &mut bool| -> bool {
            let reserve = 48;
            if buf.len() + line.len() + reserve > cap {
                *trunc = true;
                return false;
            }
            buf.push_str(line);
            true
        };

        let fmt_entry = |e: &WhyEntry| -> String {
            let key_part = e
                .key
                .as_deref()
                .map(|k| format!(" ({})", esc(k)))
                .unwrap_or_default();
            let brain_part = match e.brain.as_deref() {
                Some(b) if b != crate::PRIMARY_ALIAS => {
                    let mode = match e.brain_mode.as_deref() {
                        Some("rw") => crate::AttachMode::ReadWrite,
                        _ => crate::AttachMode::ReadOnly,
                    };
                    format!(" {}", guide::brain_provenance_tag(&esc(b), mode))
                }
                Some(crate::PRIMARY_ALIAS) if is_federated => {
                    format!(
                        " {}",
                        guide::brain_provenance_tag(
                            crate::PRIMARY_ALIAS,
                            crate::AttachMode::ReadWrite
                        )
                    )
                }
                _ => String::new(),
            };
            let date_part = if let Some(inv) = e.invalid_at {
                format!("{} -> {}", date_of(e.created_at), date_of(inv))
            } else {
                date_of(e.created_at)
            };
            let content = one_line_trim(&esc(&e.content), 280);
            let mut event_part = String::new();
            if e.event_id.is_some() || e.commit_message.is_some() || !e.coupled_keys.is_empty() {
                let mut parts = Vec::new();
                if let Some(eid) = e.event_id.as_deref() {
                    parts.push(format!("event={}", esc(eid)));
                }
                if let Some(msg) = e.commit_message.as_deref() {
                    parts.push(format!("\"{}\"", one_line_trim(&esc(msg), 80)));
                }
                if !e.coupled_keys.is_empty() {
                    let keys: Vec<String> = e.coupled_keys.iter().map(|k| esc(k)).collect();
                    parts.push(format!("coupled: {}", keys.join(", ")));
                }
                event_part = format!("  [{}]", parts.join(" · "));
            }
            format!(
                "- {} [{}]{}{} {}: {}{}\n",
                esc(narrative_badge(e)),
                date_part,
                brain_part,
                key_part,
                e.id,
                content,
                event_part
            )
        };

        if !self.degraded.is_empty() && push_line(&mut out, "\nDegraded brains:\n", &mut truncated)
        {
            for notice in &self.degraded {
                let line = format!("- {}\n", esc(notice));
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
        }

        if self.facts.is_empty() && self.unconfirmed.is_empty() && self.hypotheses.is_empty() {
            let _ = push_line(
                &mut out,
                "\n[Unknown] No confirmed [Fact] or anchored record matches this target within the requested window.\n",
                &mut truncated,
            );
        }

        if !self.facts.is_empty() {
            if self.status == "unknown_primary_attached_only" {
                let _ = push_line(
                    &mut out,
                    "\n[Unknown on primary · attached Fact only]\n",
                    &mut truncated,
                );
            }
            if push_line(&mut out, "\nConfirmed Facts:\n", &mut truncated) {
                for e in &self.facts {
                    if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                        break;
                    }
                }
            }
        } else if !self.unconfirmed.is_empty() || !self.hypotheses.is_empty() {
            let _ = push_line(
                &mut out,
                "\n[Unknown · no confirmed Fact yet]\n",
                &mut truncated,
            );
        }

        if !truncated
            && !self.unconfirmed.is_empty()
            && push_line(&mut out, "\nUnconfirmed:\n", &mut truncated)
        {
            for e in &self.unconfirmed {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.hypotheses.is_empty()
            && push_line(&mut out, "\nHypotheses:\n", &mut truncated)
        {
            for e in &self.hypotheses {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.history.is_empty()
            && push_line(
                &mut out,
                "\nHistory (Superseded / Stale -- historical only, do not use as current):\n",
                &mut truncated,
            )
        {
            for e in &self.history {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.related_tasks.is_empty()
            && push_line(&mut out, "\nRelated Tasks:\n", &mut truncated)
        {
            for t in &self.related_tasks {
                let line = format!(
                    "- [{}] {} — {}\n",
                    esc(&t.status),
                    esc(&t.slug),
                    one_line_trim(&esc(&t.title), 160)
                );
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.related_findings.is_empty()
            && push_line(&mut out, "\nRelated Findings:\n", &mut truncated)
        {
            for f in &self.related_findings {
                let line = format!(
                    "- [{} {} {}] {} — {}\n",
                    esc(&f.status),
                    esc(&f.category),
                    esc(&f.priority),
                    esc(&f.id),
                    one_line_trim(&esc(&f.title), 160)
                );
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.open_questions.is_empty()
            && push_line(&mut out, "\nOpen Questions:\n", &mut truncated)
        {
            for q in &self.open_questions {
                let line = format!(
                    "- [{}] {} {}\n",
                    date_of(q.created_at),
                    q.id,
                    one_line_trim(&esc(&q.content), 200)
                );
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
        }

        if truncated {
            out.push_str("\n(truncated to budget; rerun with a larger --budget)\n");
        }
        (out, truncated)
    }
}

/// Options for [`crate::Mnemo::brief`] and [`crate::brief_from_export`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BriefOptions {
    /// Optional start date (`YYYY-MM-DD`) or git revision (`HEAD~5`, `v0.25.0`).
    pub since: Option<String>,
    /// Optional `--ref` prefix filter (e.g. `src/auth` or `file:src/auth`).
    pub ref_prefix: Option<String>,
    /// Explicit changed repository file paths to scope the brief.
    pub files: Vec<String>,
    /// Optional git diff range (e.g. `origin/main...HEAD`) resolved via
    /// `git diff --name-only <range>`.
    pub diff: Option<String>,
    /// Include `Mnemo-Ref: <key|id>` commit trailer pointers for PR descriptions.
    pub pr: bool,
    /// Byte budget for rendered Markdown output (default: 8192).
    pub budget_bytes: usize,
    /// Optional repository working directory for resolving git refs and ref drift.
    pub workdir: Option<PathBuf>,
}

impl Default for BriefOptions {
    fn default() -> Self {
        Self {
            since: None,
            ref_prefix: None,
            files: Vec::new(),
            diff: None,
            pr: false,
            budget_bytes: DEFAULT_BRIEF_BUDGET_BYTES,
            workdir: None,
        }
    }
}

impl BriefOptions {
    /// Set `--since` (either `YYYY-MM-DD` or a git ref).
    pub fn since(mut self, s: impl Into<String>) -> Self {
        self.since = Some(s.into());
        self
    }

    /// Set `--ref` prefix filter.
    pub fn ref_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.ref_prefix = Some(prefix.into());
        self
    }

    /// Scope the brief to records matching any of these changed repository file paths.
    pub fn files(mut self, files: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.files = files.into_iter().map(Into::into).collect();
        self
    }

    /// Scope the brief to files changed in a git diff range (e.g. `origin/main...HEAD`).
    pub fn diff(mut self, range: impl Into<String>) -> Self {
        self.diff = Some(range.into());
        self
    }

    /// Toggle PR trailer output (`Mnemo-Ref: <key|id>`).
    pub fn pr(mut self, enabled: bool) -> Self {
        self.pr = enabled;
        self
    }

    /// Set rendered byte budget.
    pub fn budget(mut self, bytes: usize) -> Self {
        self.budget_bytes = bytes.max(256);
        self
    }

    /// Set repository working directory.
    pub fn workdir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.workdir = Some(dir.into());
        self
    }
}

/// Strictly read-only, redacted decision brief returned by [`crate::Mnemo::brief`]
/// and [`crate::brief_from_export`].
#[derive(Clone, Debug, Serialize)]
#[non_exhaustive]
pub struct BriefReport {
    /// Human-readable `--since` label (date or git ref), if given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_label: Option<String>,
    /// Resolved lower-bound timestamp (unix seconds), if `--since` was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ts: Option<i64>,
    /// Applied `--ref` prefix filter, if given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_prefix: Option<String>,
    /// Active confirmed `[Fact]` records (redacted), excluding live `dead_end.*` / `lesson.*`.
    pub facts: Vec<WhyEntry>,
    /// Live `dead_end.*` and `lesson.*` records (redacted), rendered in `## Dead Ends Avoided`.
    #[serde(default)]
    pub dead_ends: Vec<WhyEntry>,
    /// Live `[Unconfirmed]` records (redacted).
    pub unconfirmed: Vec<WhyEntry>,
    /// Live `[Hypothesis]` records (redacted).
    pub hypotheses: Vec<WhyEntry>,
    /// `[Superseded]` and `[Stale | drifted]` records (redacted).
    pub superseded_or_stale: Vec<WhyEntry>,
    /// Explicit `[Unknown]` evidence gaps (e.g. git-touched files with no confirmed decision).
    pub unknowns: Vec<String>,
    /// Optional `Mnemo-Ref: <key|id>` commit trailer lines (when `pr == true`).
    pub pr_trailers: Vec<String>,
    /// Whether rendered Markdown output was truncated to fit `budget_bytes`.
    pub truncated: bool,
}

impl BriefReport {
    /// Render clean, redacted Markdown suitable for GitHub PR descriptions or
    /// stakeholder updates, strictly bounded by `budget` bytes.
    pub fn render_markdown(&self, budget: usize) -> (String, bool) {
        self.render_inner(budget, false)
    }

    /// Render MCP-safe Markdown framed with [`guide::FRAMING`] and
    /// [`guide::escape_brain`].
    pub fn render_mcp(&self, budget: usize) -> (String, bool) {
        self.render_inner(budget, true)
    }

    fn render_inner(&self, budget: usize, mcp_safe: bool) -> (String, bool) {
        let cap = budget.max(256);
        let mut out = String::new();
        let mut truncated = false;
        let esc = |s: &str| -> String {
            if mcp_safe {
                guide::escape_brain(s)
            } else {
                s.to_string()
            }
        };

        if mcp_safe {
            out.push_str(guide::FRAMING);
            out.push('\n');
        }
        out.push_str("# Decision Brief");
        if let Some(ref lbl) = self.since_label {
            out.push_str(&format!(" (since {})", esc(lbl)));
        }
        if let Some(ref pfx) = self.ref_prefix {
            out.push_str(&format!(" [ref: {}]", esc(pfx)));
        }
        out.push('\n');

        let push_line = |buf: &mut String, line: &str, trunc: &mut bool| -> bool {
            let reserve = 48;
            if buf.len() + line.len() + reserve > cap {
                *trunc = true;
                return false;
            }
            buf.push_str(line);
            true
        };

        let fmt_entry = |e: &WhyEntry| -> String {
            let key_part = e
                .key
                .as_deref()
                .map(|k| format!(" `{}`", esc(k)))
                .unwrap_or_default();
            let content = one_line_trim(&esc(&e.content), 280);
            format!(
                "- {} [{}]{}: {}\n",
                esc(narrative_badge(e)),
                date_of(e.created_at),
                key_part,
                content
            )
        };

        if push_line(&mut out, "\n## Confirmed Decisions\n", &mut truncated) {
            if self.facts.is_empty() {
                let _ = push_line(
                    &mut out,
                    "- [Unknown] No confirmed `[Fact]` records in this scope.\n",
                    &mut truncated,
                );
            } else {
                for e in &self.facts {
                    if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                        break;
                    }
                }
            }
        }

        if !truncated
            && !self.dead_ends.is_empty()
            && push_line(&mut out, "\n## Dead Ends Avoided\n", &mut truncated)
        {
            for e in &self.dead_ends {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && (!self.unconfirmed.is_empty() || !self.hypotheses.is_empty())
            && push_line(&mut out, "\n## Unconfirmed & Hypotheses\n", &mut truncated)
        {
            for e in self.unconfirmed.iter().chain(self.hypotheses.iter()) {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.superseded_or_stale.is_empty()
            && push_line(
                &mut out,
                "\n## History (Superseded / Stale -- historical only, do not use as current)\n",
                &mut truncated,
            )
        {
            for e in &self.superseded_or_stale {
                if !push_line(&mut out, &fmt_entry(e), &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.unknowns.is_empty()
            && push_line(&mut out, "\n## Open Gaps [Unknown]\n", &mut truncated)
        {
            for gap in &self.unknowns {
                let line = format!("- {}\n", esc(gap));
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
        }

        if !truncated
            && !self.pr_trailers.is_empty()
            && push_line(&mut out, "\n## Commit Trailers\n```text\n", &mut truncated)
        {
            for tr in &self.pr_trailers {
                let line = format!("{}\n", esc(tr));
                if !push_line(&mut out, &line, &mut truncated) {
                    break;
                }
            }
            let _ = push_line(&mut out, "```\n", &mut truncated);
        }

        if truncated {
            out.push_str("\n*(truncated to budget; rerun with a larger --budget)*\n");
        }
        (out, truncated)
    }
}

/// Render-only narrative badge override for `WhyReport::render_text` and
/// `BriefReport::render_markdown` (`REV-037.1`, `REV-038.1`): frames
/// superseded entries unmistakably as historical-only while keeping
/// `EpistemicState::label() == "superseded"` and compact `inspect`/`render`
/// badges (`"[Superseded]"`) unchanged.
fn narrative_badge(e: &WhyEntry) -> &str {
    if matches!(e.epistemic, EpistemicState::Superseded { .. }) {
        "[Superseded -- historical only, not current]"
    } else {
        &e.badge
    }
}

fn one_line_trim(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Parse a `YYYY-MM-DD` calendar date into unix seconds at UTC midnight
/// (`00:00:00`).
pub fn parse_date_ymd(s: &str) -> Result<i64> {
    let trimmed = s.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return Err(MnemoError::Invalid(format!(
            "invalid date '{s}': expected YYYY-MM-DD"
        )));
    }
    let y: i64 = parts[0]
        .parse()
        .map_err(|_| MnemoError::Invalid(format!("invalid year in date '{s}'")))?;
    let m: u32 = parts[1]
        .parse()
        .map_err(|_| MnemoError::Invalid(format!("invalid month in date '{s}'")))?;
    let d: u32 = parts[2]
        .parse()
        .map_err(|_| MnemoError::Invalid(format!("invalid day in date '{s}'")))?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(MnemoError::Invalid(format!(
            "invalid calendar date '{s}': month/day out of range"
        )));
    }
    let days = days_from_civil(y, m, d);
    // Validate round-trip (catches Feb 30, Apr 31, etc.).
    let check = date_of(days * 86_400);
    if check != trimmed {
        return Err(MnemoError::Invalid(format!(
            "invalid calendar date '{s}' (resolved to {check})"
        )));
    }
    Ok(days * 86_400)
}

/// Howard Hinnant's `days_from_civil` (days since 1970-01-01).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Parse a `--between YYYY-MM-DD..YYYY-MM-DD` date range into inclusive unix
/// timestamps `(start_midnight, end_23_59_59)`.
pub fn parse_between(s: &str) -> Result<(i64, i64)> {
    let (a, b) = s.trim().split_once("..").ok_or_else(|| {
        MnemoError::Invalid(format!(
            "invalid --between '{s}': expected YYYY-MM-DD..YYYY-MM-DD"
        ))
    })?;
    let start = parse_date_ymd(a)?;
    let end_day = parse_date_ymd(b)?;
    if end_day < start {
        return Err(MnemoError::Invalid(format!(
            "invalid --between '{s}': end date precedes start date"
        )));
    }
    Ok((start, end_day + 86_399))
}

/// Normalize an artifact ref for canonical comparison: strips leading `./`,
/// converts `\` to `/`, and strips optional `file:` prefix for path refs while
/// preserving typed prefixes (`git:`, `pr:`, `doc:`, `campaign:`, `url:`,
/// `ticket:`).
pub fn normalize_ref(raw: &str) -> String {
    let t = raw.trim().replace('\\', "/");
    if let Some(rest) = t.strip_prefix("file:") {
        let bare = rest.trim_start_matches("./");
        return format!("file:{bare}");
    }
    if t.contains(':') {
        return t;
    }
    t.trim_start_matches("./").to_string()
}

/// Strip `file:` prefix and optional `@<sha>` suffix from a normalized ref when
/// it represents a file path.
fn strip_file_and_sha(norm: &str) -> (&str, Option<&str>) {
    let body = norm.strip_prefix("file:").unwrap_or(norm);
    if !body.contains(':') {
        if let Some((path, sha)) = body.split_once('@') {
            return (path, Some(sha));
        }
    }
    (body, None)
}

/// `true` iff a stored ref (`file:src/auth.rs@abc123`, `src/auth.rs`, `pr:42`,
/// `git:deadbee`, etc.) matches `target` (`src/auth.rs`, `file:src/auth.rs`,
/// `pr:42`, etc.).
pub fn ref_matches_target(stored_ref: &str, target: &str) -> bool {
    let sn = normalize_ref(stored_ref);
    let tn = normalize_ref(target);
    if sn.is_empty() || tn.is_empty() {
        return false;
    }
    if sn == tn {
        return true;
    }
    let (sp, s_sha) = strip_file_and_sha(&sn);
    let (tp, t_sha) = strip_file_and_sha(&tn);
    // Typed non-file refs (`pr:`, `git:`, `doc:`, `url:`, `ticket:`, `campaign:`)
    // must match exactly or by git short-SHA prefix.
    if sn.contains(':') && !sn.starts_with("file:") {
        if let (Some(sa), Some(ta)) = (sn.strip_prefix("git:"), tn.strip_prefix("git:")) {
            if sa.len() >= 7 && ta.len() >= 7 && (sa.starts_with(ta) || ta.starts_with(sa)) {
                return true;
            }
        }
        return false;
    }
    if tn.contains(':') && !tn.starts_with("file:") {
        return false;
    }
    if sp == tp {
        // If target specified an explicit `@sha`, require sha match too.
        if let Some(want_sha) = t_sha {
            return s_sha
                .is_some_and(|have| have.starts_with(want_sha) || want_sha.starts_with(have));
        }
        return true;
    }
    false
}

/// `true` iff a stored ref matches `prefix` (for `mnemo brief --ref <prefix>`).
pub fn ref_matches_prefix(stored_ref: &str, prefix: &str) -> bool {
    let sn = normalize_ref(stored_ref);
    let pn = normalize_ref(prefix);
    if sn.is_empty() || pn.is_empty() {
        return false;
    }
    if sn.starts_with(&pn) {
        return true;
    }
    let (sp, _) = strip_file_and_sha(&sn);
    let (pp, _) = strip_file_and_sha(&pn);
    if (sn.starts_with("file:") || !sn.contains(':'))
        && (pn.starts_with("file:") || !pn.contains(':'))
    {
        return sp.starts_with(pp);
    }
    false
}

/// `true` iff a stored path ref matches `changed_file` either exactly
/// ([`ref_matches_target`]) or as a segment-bounded parent directory (e.g.
/// `file:src/store` or `src/store/` matches `src/store/recall.rs`, while
/// `src/auth` does NOT match `src/auth_v2.rs`).
pub fn ref_matches_file(stored_ref: &str, changed_file: &str) -> bool {
    if ref_matches_target(stored_ref, changed_file) {
        return true;
    }
    let sn = normalize_ref(stored_ref);
    let cn = normalize_ref(changed_file);
    if sn.is_empty() || cn.is_empty() {
        return false;
    }
    if (sn.contains(':') && !sn.starts_with("file:"))
        || (cn.contains(':') && !cn.starts_with("file:"))
    {
        return false;
    }
    let (sp, _) = strip_file_and_sha(&sn);
    let (cp, _) = strip_file_and_sha(&cn);
    let sp = sp.trim_end_matches('/');
    let cp = cp.trim_end_matches('/');
    if sp.is_empty() || cp.is_empty() {
        return false;
    }
    sp == cp || (cp.starts_with(sp) && cp.as_bytes().get(sp.len()) == Some(&b'/'))
}
