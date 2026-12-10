//! v0.26.0 (`spec.v0260` rev 2, `REV-028.1`, `REV-031.3`, `REV-031.4`):
//! 4-state epistemic provenance core (`Fact`, `Unconfirmed`, `Hypothesis`,
//! `Stale`, `Superseded`, `Unknown`) and explicit confirmation primitives
//! (`Mnemo::confirm_memory`, `Mnemo::confirm_from_commit`).
//!
//! Zero file-format bump (stays v9): all epistemic state lives in reserved
//! `_mnemo.*` metadata keys (`_mnemo.epistemic`, `_mnemo.confirmed_at`,
//! `_mnemo.confirmed_by`, `_mnemo.confirmed_via`).

use std::collections::HashSet;

use serde::Serialize;
use serde_json::Value;

use crate::memory::{
    stale_since, Memory, MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY, MNEMO_META_EPISTEMIC,
    MNEMO_META_INVALID_AT, MNEMO_META_KIND, MNEMO_META_REFS, MNEMO_META_SOURCE_THREAD,
    MNEMO_META_SOURCE_TURNS, MNEMO_META_SUPERSEDED_BY,
};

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
