//! v0.24.0 (`REV-027.3`): safe near-duplicate fact detection and merge.
//!
//! [`Mnemo::find_duplicates`] is strictly read-only and scans only live,
//! unexpired, non-superseded `ROW_KIND_FACT` records (never turns, essence,
//! coordination, findings, tombstones, or scaffold/onboarding manifests).
//!
//! Safety guards (all enforced by default):
//! 1. **High vector similarity**: cosine similarity `>= 0.94` (configurable).
//! 2. **Lexical overlap**: normalized token Jaccard `>= 0.55` (configurable).
//! 3. **Exact identifier / version / numeric match**: reject any pair whose
//!    extracted code identifiers ([`crate::ident::identifiers`]) or
//!    digit-bearing tokens (`v0.21.0` vs `v0.22.0`, `RB-019.1` vs `RB-019.2`,
//!    `port 8080` vs `port 8081`, dates, counts, PR numbers) differ.
//! 4. **Key & visibility isolation**: never auto-merge across distinct explicit
//!    `_mnemo.key` slots or across distinct visibility scopes, agent scopes, or
//!    `Scope` (`Private` vs `Shared`). Only unkeyed records can be superseded as
//!    duplicates; when a keyed record matches an unkeyed duplicate, the keyed
//!    record is always the survivor.
//! 5. **Non-destructive merge**: [`Mnemo::apply_dedupe`] marks duplicates with
//!    `_mnemo.superseded_by` via [`Mnemo::supersede`] — it never hard-deletes.

use std::collections::{BTreeMap, BTreeSet};

use super::records::{ROW_KIND_FACT, ROW_SUPERSEDED};
use super::*;
use crate::VisibilitySet;

/// Default minimum cosine similarity for near-duplicate fact detection.
pub const DEFAULT_DEDUPE_COSINE_THRESHOLD: f32 = 0.94;

/// Default minimum normalized token Jaccard similarity for near-duplicate
/// fact detection.
pub const DEFAULT_DEDUPE_JACCARD_THRESHOLD: f32 = 0.55;

/// Options controlling [`Mnemo::find_duplicates`].
#[derive(Clone, Debug)]
pub struct DedupeOptions {
    /// Minimum cosine similarity in `(0.0, 1.0]` (default `0.94`).
    pub cosine_threshold: f32,
    /// Minimum normalized token Jaccard similarity in `[0.0, 1.0]` (default `0.55`).
    pub jaccard_threshold: f32,
    /// Reject pairs whose extracted identifiers or digit-bearing tokens
    /// (versions, numbers, issue IDs, flags) differ (default `true`).
    pub check_ident_mismatch: bool,
    /// Visibility filter (defaults to [`VisibilitySet::DEFAULT`], i.e. `public`
    /// and `team`, so `private` previews are never exposed unless requested;
    /// merges are always strictly isolated within each visibility level).
    pub visibility: VisibilitySet,
}

impl Default for DedupeOptions {
    fn default() -> Self {
        Self {
            cosine_threshold: DEFAULT_DEDUPE_COSINE_THRESHOLD,
            jaccard_threshold: DEFAULT_DEDUPE_JACCARD_THRESHOLD,
            check_ident_mismatch: true,
            visibility: VisibilitySet::DEFAULT,
        }
    }
}

/// One detected near-duplicate fact pair (`duplicate_id` -> `keep_id`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct DuplicatePair {
    /// Canonical survivor that stays live.
    pub keep_id: Ulid,
    /// Optional explicit key on `keep_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_key: Option<String>,
    /// First line / preview of `keep_id`'s content.
    pub keep_preview: String,
    /// Older unkeyed duplicate that `--apply` will supersede.
    pub duplicate_id: Ulid,
    /// First line / preview of `duplicate_id`'s content.
    pub duplicate_preview: String,
    /// Cosine similarity between the two vectors.
    pub cosine: f32,
    /// Normalized token Jaccard similarity between the two contents.
    pub jaccard: f32,
    /// Shared visibility level (`public`, `team`, or `private`).
    pub visibility: String,
    /// Shared agent slot.
    pub agent_id: String,
}

/// Result of [`Mnemo::apply_dedupe`].
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct DedupeApplyReport {
    /// Pairs superseded during this run.
    pub superseded: usize,
    /// Pairs already superseded / unchanged.
    pub unchanged: usize,
    /// Duplicate IDs that were marked `_mnemo.superseded_by`.
    pub superseded_ids: Vec<Ulid>,
}

/// Exact critical tokens that must match between two facts before they can be
/// considered near-duplicates:
/// 1. Every code/technical identifier from [`crate::ident::identifiers`].
/// 2. Every digit-bearing token (versions like `v0.21.0`, findings like
///    `RB-019.1`, PR numbers, dates, ports, thresholds, counts).
pub(crate) fn critical_tokens(text: &str) -> BTreeSet<String> {
    const OUTER_PUNCT: &[char] = &[
        '.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '`',
    ];
    let mut set: BTreeSet<String> = crate::ident::identifiers(text).into_iter().collect();
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(OUTER_PUNCT);
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.bytes().any(|b| b.is_ascii_digit()) {
            set.insert(trimmed.to_string());
        }
        // Also split on common path/delimiter boundaries inside compound
        // punctuation like `(v0.21.0)` or `#226,` or `foo/v1.2`.
        for sub in trimmed.split(['(', ')', '[', ']', '{', '}', ',', ';', '"', '\'', '`']) {
            let s = sub.trim_matches(OUTER_PUNCT);
            if !s.is_empty() && s.bytes().any(|b| b.is_ascii_digit()) {
                set.insert(s.to_string());
            }
        }
    }
    set
}

/// Normalized lowercase alphanumeric token set for Jaccard similarity.
pub(crate) fn normalized_tokens(text: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            set.insert(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        set.insert(cur);
    }
    set
}

/// Jaccard similarity `|a ∩ b| / |a ∪ b|` on normalized token sets.
pub(crate) fn token_jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        inter as f32 / union as f32
    }
}

/// Cosine similarity between two equal-width vectors (0.0 on zero norm or
/// width mismatch).
fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let fx = f64::from(x);
        let fy = f64::from(y);
        dot += fx * fy;
        na += fx * fx;
        nb += fy * fy;
    }
    let denom = (na * nb).sqrt();
    if denom == 0.0 || !denom.is_finite() {
        0.0
    } else {
        (dot / denom) as f32
    }
}

fn preview_line(s: &str) -> String {
    let first = s.lines().next().unwrap_or("").trim();
    if first.chars().count() <= 120 {
        first.to_string()
    } else {
        let mut out: String = first.chars().take(119).collect();
        out.push('…');
        out
    }
}

struct FactCand {
    id: Ulid,
    created_at: i64,
    key: Option<String>,
    visibility: String,
    agent_id: String,
    content_preview: String,
    vector: Vec<f32>,
    norm_tokens: BTreeSet<String>,
    crit_tokens: BTreeSet<String>,
}

impl Mnemo {
    /// v0.24.0 (`REV-027.3`): find safe near-duplicate pairs among live,
    /// unexpired, non-superseded facts. Strictly read-only: never modifies the
    /// brain.
    pub fn find_duplicates(&mut self, opts: &DedupeOptions) -> Result<Vec<DuplicatePair>> {
        if !(0.0..=1.0).contains(&opts.cosine_threshold) || !opts.cosine_threshold.is_finite() {
            return Err(MnemoError::Invalid(format!(
                "dedupe: cosine_threshold must be in [0.0, 1.0]; got {}",
                opts.cosine_threshold
            )));
        }
        if !(0.0..=1.0).contains(&opts.jaccard_threshold) || !opts.jaccard_threshold.is_finite() {
            return Err(MnemoError::Invalid(format!(
                "dedupe: jaccard_threshold must be in [0.0, 1.0]; got {}",
                opts.jaccard_threshold
            )));
        }

        self.ensure_key_caches()?;
        let now = memory::now_secs();
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT && r.flags & ROW_SUPERSEDED == 0)
            })
            .cloned()
            .collect();

        // Partition by strict isolation bucket: (agent_id, is_shared, visibility).
        let mut buckets: BTreeMap<(String, bool, String), Vec<FactCand>> = BTreeMap::new();
        for e in entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory(&e)?;
            if m.is_expired(now) {
                continue;
            }
            if m.metadata.contains_key(MNEMO_META_KIND)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || is_manifest(&m)
                || crud::is_onboarding(&m)
            {
                continue;
            }
            let vis = crate::memory::visibility_of(&m).to_string();
            if !opts.visibility.shows_level(&vis) {
                continue;
            }
            if embed::is_zero_vector(&m.vector) {
                continue;
            }
            let key = m
                .metadata
                .get(MNEMO_META_KEY)
                .and_then(Value::as_str)
                .map(str::to_string);
            let is_shared = m.scope == Scope::Shared;
            let bucket_key = (m.agent_id.clone(), is_shared, vis.clone());
            let crit_tokens = if opts.check_ident_mismatch {
                critical_tokens(&m.content)
            } else {
                BTreeSet::new()
            };
            buckets.entry(bucket_key).or_default().push(FactCand {
                id: m.id,
                created_at: m.created_at,
                key,
                visibility: vis,
                agent_id: m.agent_id,
                content_preview: preview_line(&m.content),
                vector: m.vector,
                norm_tokens: normalized_tokens(&m.content),
                crit_tokens,
            });
        }

        let mut pairs = Vec::new();
        for (_, mut items) in buckets {
            if items.len() < 2 {
                continue;
            }
            // Deterministic order: keyed first (by key), then newest first
            // `(created_at desc, id desc)` so the canonical survivor is always
            // unambiguous.
            items.sort_by(|a, b| {
                b.key
                    .is_some()
                    .cmp(&a.key.is_some())
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| b.id.cmp(&a.id))
            });

            // Claim each unkeyed duplicate at most once under its best
            // qualifying survivor. Keyed records are never duplicates (they
            // can only be survivors, and two distinct keyed records are never
            // paired).
            let n = items.len();
            let mut claimed_as_dup = vec![false; n];
            let mut is_survivor = vec![false; n];

            for i in 0..n {
                if claimed_as_dup[i] {
                    continue;
                }
                for j in (i + 1)..n {
                    if claimed_as_dup[j] || is_survivor[j] {
                        continue;
                    }
                    // Safety: never auto-merge across distinct explicit keys,
                    // and never supersede a keyed record.
                    if items[j].key.is_some() {
                        continue;
                    }
                    if opts.check_ident_mismatch && items[i].crit_tokens != items[j].crit_tokens {
                        continue;
                    }
                    let jaccard = token_jaccard(&items[i].norm_tokens, &items[j].norm_tokens);
                    if jaccard < opts.jaccard_threshold {
                        continue;
                    }
                    let cosine = cosine_similarity(&items[i].vector, &items[j].vector);
                    if cosine < opts.cosine_threshold {
                        continue;
                    }
                    // Double-check survivor selection: if `i` is unkeyed, `i`
                    // is guaranteed >= `j` in `(created_at, id)` by the sort
                    // order above, so `i` is always the newer canonical record
                    // (or the keyed record) and `j` is the older unkeyed dup.
                    claimed_as_dup[j] = true;
                    is_survivor[i] = true;
                    pairs.push(DuplicatePair {
                        keep_id: items[i].id,
                        keep_key: items[i].key.clone(),
                        keep_preview: items[i].content_preview.clone(),
                        duplicate_id: items[j].id,
                        duplicate_preview: items[j].content_preview.clone(),
                        cosine,
                        jaccard,
                        visibility: items[i].visibility.clone(),
                        agent_id: items[i].agent_id.clone(),
                    });
                }
            }
        }

        pairs.sort_by(|a, b| {
            b.cosine
                .total_cmp(&a.cosine)
                .then_with(|| a.keep_id.cmp(&b.keep_id))
                .then_with(|| a.duplicate_id.cmp(&b.duplicate_id))
        });
        Ok(pairs)
    }

    /// v0.24.0 (`REV-027.3`): non-destructively apply detected duplicate pairs
    /// by marking each `duplicate_id` with `_mnemo.superseded_by = keep_id`
    /// via [`Mnemo::supersede`]. Never hard-deletes. Call `flush()` afterwards.
    pub fn apply_dedupe(&mut self, pairs: &[DuplicatePair]) -> Result<DedupeApplyReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let mut report = DedupeApplyReport::default();
        for p in pairs {
            match self.supersede(&p.duplicate_id, &p.keep_id)? {
                WriteOutcome::Unchanged => report.unchanged += 1,
                _ => {
                    report.superseded += 1;
                    report.superseded_ids.push(p.duplicate_id);
                }
            }
        }
        Ok(report)
    }
}
