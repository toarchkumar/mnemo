//! v0.28.0 (`spec.v0280` rev 2, `REV-034.3`, `REV-036.3`):
//! Zero-omission pinned invariants (`_mnemo.pinned = true`, optional
//! `_mnemo.pin_scope = "<name>"`).
//!
//! Pinned invariants are NEVER ranked out by vector similarity and NEVER
//! silently truncated. [`Mnemo::pinned_memories`] fails loudly with
//! [`MnemoError::PinnedOverflow`] when rendered bytes exceed the budget (unless
//! `unlimited` is true). [`crate::boot::build`] uses [`Mnemo::pinned_overview`]
//! to emit all pinned invariants verbatim when they fit or a loud
//! `[PINNED OVERFLOW]` banner listing per-scope commands when they exceed boot's
//! reserved pinned budget.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;
use ulid::Ulid;

use super::records::ROW_KIND_FACT;
use super::*;
use crate::memory::{
    now_secs, VisibilitySet, MNEMO_META_EPISTEMIC, MNEMO_META_KEY, MNEMO_META_KIND,
    MNEMO_META_PINNED, MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_SUPERSEDED_BY,
    MNEMO_META_UPDATED_AT,
};

/// Default byte budget for [`Mnemo::pinned_memories`] when not explicitly supplied.
pub const DEFAULT_PINNED_BUDGET: usize = 8_192;

/// `mnemo doctor` warning threshold for total pinned invariant size (4 KiB).
pub const PINNED_WARN_BYTES: usize = 4_096;

/// `mnemo doctor` issue threshold for total pinned invariant size (8 KiB).
pub const PINNED_ISSUE_BYTES: usize = 8_192;

/// One live pinned invariant record in deterministic `(pin_scope, key, id)` order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PinnedItem {
    /// Record ULID.
    pub id: String,
    /// Optional keyed upsert slot (`_mnemo.key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Optional pin scope (`_mnemo.pin_scope`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin_scope: Option<String>,
    /// Epistemic label (`fact`, `hypothesis`, or `unconfirmed`).
    pub epistemic: String,
    /// Verbatim content of the pinned invariant.
    pub content: String,
    /// Attached reference strings (`_mnemo.refs`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Last updated unix seconds (`_mnemo.updated_at` or `created_at`).
    pub updated_at: i64,
    /// Rendered line byte length (UTF-8 bytes).
    pub rendered_bytes: usize,
}

/// Per-scope byte and item count summary for pinned invariants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PinnedScopeSummary {
    /// Scope name, or `None` for unscoped pinned items.
    pub scope: Option<String>,
    /// Number of pinned items in this scope.
    pub count: usize,
    /// Total rendered UTF-8 bytes of items in this scope.
    pub bytes: usize,
}

/// Complete deterministic zero-omission pinned invariants report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PinnedReport {
    /// Active scope filter, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// All matching pinned items, sorted deterministically by `(pin_scope, key, id)`.
    pub items: Vec<PinnedItem>,
    /// Total rendered UTF-8 bytes across `items`.
    pub total_bytes: usize,
    /// Per-scope item count and rendered byte breakdown.
    pub scopes: Vec<PinnedScopeSummary>,
    /// Deterministic verbatim Markdown rendering of every item in `items`.
    pub rendered: String,
}

fn format_pinned_line(item: &PinnedItem) -> String {
    let scope_tag = match &item.pin_scope {
        Some(s) => format!("[pinned:{s}]"),
        None => "[pinned]".to_string(),
    };
    let ident = item.key.as_deref().unwrap_or(item.id.as_str());
    let mut line = format!(
        "- {scope_tag} [{}] {ident}: {}",
        item.epistemic, item.content
    );
    if !item.refs.is_empty() {
        line.push_str(&format!(" (refs: {})", item.refs.join(", ")));
    }
    line
}

impl Mnemo {
    /// Collect all live, non-superseded, non-expired pinned fact records
    /// visible under `vis` in deterministic `(pin_scope, key, id)` order.
    ///
    /// Never ranks by vector similarity and never truncates. When `unlimited`
    /// is `false` and the total rendered bytes exceed `budget_bytes` (default
    /// [`DEFAULT_PINNED_BUDGET`]), returns [`MnemoError::PinnedOverflow`].
    pub fn pinned_memories(
        &mut self,
        scope: Option<&str>,
        budget_bytes: Option<usize>,
        unlimited: bool,
        vis: VisibilitySet,
    ) -> Result<PinnedReport> {
        let scope_filter = match scope {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() {
                    return Err(MnemoError::Invalid(
                        "pinned: --scope must not be empty".into(),
                    ));
                }
                Some(t.to_string())
            }
            None => None,
        };
        if let Some(0) = budget_bytes {
            if !unlimited {
                return Err(MnemoError::Invalid(
                    "pinned: --budget must be at least 1 byte (or pass --unlimited)".into(),
                ));
            }
        }

        let now = now_secs();
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted && e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT))
            .cloned()
            .collect();

        let mut matched: Vec<(String, String, Ulid, PinnedItem)> = Vec::new();
        for e in entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || meta_str(&m, MNEMO_META_KIND).is_some()
                || is_manifest(&m)
                || !vis.shows(&m)
            {
                continue;
            }
            if m.metadata.get(MNEMO_META_PINNED) != Some(&Value::Bool(true)) {
                continue;
            }
            let pin_scope = meta_str(&m, MNEMO_META_PIN_SCOPE)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if let Some(ref want) = scope_filter {
                if pin_scope.as_deref() != Some(want.as_str()) {
                    continue;
                }
            }
            let key = meta_str(&m, MNEMO_META_KEY).map(String::from);
            let epistemic = meta_str(&m, MNEMO_META_EPISTEMIC)
                .unwrap_or("unconfirmed")
                .to_string();
            let refs: Vec<String> = m
                .metadata
                .get(MNEMO_META_REFS)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let updated_at = m
                .metadata
                .get(MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(m.created_at);
            let mut item = PinnedItem {
                id: m.id.to_string(),
                key: key.clone(),
                pin_scope: pin_scope.clone(),
                epistemic,
                content: m.content.clone(),
                refs,
                updated_at,
                rendered_bytes: 0,
            };
            let line = format_pinned_line(&item);
            item.rendered_bytes = line.len();
            matched.push((
                pin_scope.unwrap_or_default(),
                key.unwrap_or_default(),
                m.id,
                item,
            ));
        }

        // Deterministic sort: (pin_scope, key, id).
        matched.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });

        let mut items = Vec::with_capacity(matched.len());
        let mut lines = Vec::with_capacity(matched.len());
        let mut by_scope: BTreeMap<Option<String>, (usize, usize)> = BTreeMap::new();
        for (_, _, _, item) in matched {
            let line = format_pinned_line(&item);
            let entry = by_scope.entry(item.pin_scope.clone()).or_insert((0, 0));
            entry.0 += 1;
            // Include the separating newline byte when counting per-scope size.
            entry.1 += line.len() + 1;
            lines.push(line);
            items.push(item);
        }

        let rendered = lines.join("\n");
        let total_bytes = rendered.len();
        let scopes: Vec<PinnedScopeSummary> = by_scope
            .into_iter()
            .map(|(s, (count, bytes))| PinnedScopeSummary {
                scope: s,
                count,
                bytes,
            })
            .collect();

        if !unlimited {
            let limit = budget_bytes.unwrap_or(DEFAULT_PINNED_BUDGET);
            if total_bytes > limit {
                return Err(MnemoError::PinnedOverflow {
                    scope: scope_filter,
                    needed_bytes: total_bytes,
                    budget_bytes: limit,
                    count: items.len(),
                });
            }
        }

        Ok(PinnedReport {
            scope: scope_filter,
            items,
            total_bytes,
            scopes,
            rendered,
        })
    }

    /// Read-only unlimited overview of all live pinned invariants under `vis`,
    /// used by `mnemo boot` and `mnemo doctor` so they never error on overflow.
    pub fn pinned_overview(&mut self, vis: VisibilitySet) -> Result<PinnedReport> {
        self.pinned_memories(None, None, true, vis)
    }

    /// Pin or unpin an existing live fact record by ULID or live key, optionally
    /// updating or clearing `_mnemo.pin_scope`.
    pub fn set_pinned(
        &mut self,
        id_or_key: &str,
        pinned: bool,
        pin_scope: Option<Option<String>>,
    ) -> Result<Memory> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let idx = self.resolve_live_id_or_key_pub(id_or_key)?;
        let entry = self.catalog[idx].clone();
        let existing = self.read_memory(&entry)?;
        super::policy::check_not_policy_record(&existing, None, "set_pinned")?;
        if meta_str(&existing, MNEMO_META_KIND).is_some()
            || existing.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
        {
            return Err(MnemoError::Invalid(
                "set_pinned: only live fact records can be pinned or unpinned".into(),
            ));
        }

        let mut patch = MemoryPatch::default();
        let mut caller_keys = Map::new();
        if pinned {
            caller_keys.insert(MNEMO_META_PINNED.into(), Value::Bool(true));
            if let Some(scope_opt) = pin_scope {
                match scope_opt {
                    Some(s) => {
                        crate::memory::check_caller_key(
                            MNEMO_META_PIN_SCOPE,
                            &Value::String(s.clone()),
                        )
                        .map_err(MnemoError::Invalid)?;
                        caller_keys.insert(MNEMO_META_PIN_SCOPE.into(), Value::String(s));
                    }
                    None => {
                        caller_keys.insert(MNEMO_META_PIN_SCOPE.into(), Value::Null);
                    }
                }
            }
        } else {
            caller_keys.insert(MNEMO_META_PINNED.into(), Value::Null);
            caller_keys.insert(MNEMO_META_PIN_SCOPE.into(), Value::Null);
        }
        patch.caller_keys = Some(caller_keys);
        self.update(&existing.id, patch)?;
        self.get(&existing.id)
    }
}
