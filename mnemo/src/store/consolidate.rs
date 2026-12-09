//! v0.24.0 (`REV-012.1`, `REV-027.1`): zero-API-key, strictly read-only
//! 4-phase memory consolidation prep (`Orient -> Gather -> Deltas -> Verify`).
//!
//! Produces a bounded, deterministic packet for an already-connected coding
//! agent (via CLI `mnemo consolidate --candidates` or the MCP `consolidate`
//! prompt) so the agent emits discrete keyed deltas honoring Engineering
//! Rules 1 & 2 (never rewriting stored blobs wholesale, zero external LLM API
//! keys, zero file mutation).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::records::{ROW_KIND_FACT, ROW_KIND_TURN, ROW_SUPERSEDED};
use super::threads::{clip_utf8_ellipsis, one_line_clipped};
use super::*;
use crate::VisibilitySet;

/// Default UTF-8 byte budget for consolidation packets.
pub const DEFAULT_CONSOLIDATE_BUDGET_BYTES: usize = 8_192;

/// Options controlling [`Mnemo::consolidate_candidates`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ConsolidateOptions {
    /// Optional lower bound (unix seconds) on turn timestamps to include.
    /// `None` considers all unconsolidated non-marker turns.
    pub since: Option<i64>,
    /// UTF-8 byte budget for the rendered packet (default 8,192).
    pub budget_bytes: usize,
    /// Optional git working directory for git-anchored stale file ref checks.
    pub workdir: Option<PathBuf>,
    /// Visibility levels visible to this consolidation pass (default public + team).
    pub visibility: VisibilitySet,
}

impl Default for ConsolidateOptions {
    fn default() -> Self {
        Self {
            since: None,
            budget_bytes: DEFAULT_CONSOLIDATE_BUDGET_BYTES,
            workdir: None,
            visibility: VisibilitySet::DEFAULT,
        }
    }
}

impl ConsolidateOptions {
    /// Filter turns to those created at or after `unix_secs`.
    pub fn since(mut self, unix_secs: Option<i64>) -> Self {
        self.since = unix_secs;
        self
    }

    /// Set the UTF-8 byte budget for the rendered packet.
    pub fn budget_bytes(mut self, bytes: usize) -> Self {
        self.budget_bytes = bytes;
        self
    }

    /// Set an optional git working directory for git-anchored stale ref checks.
    pub fn workdir(mut self, dir: Option<PathBuf>) -> Self {
        self.workdir = dir;
        self
    }
}

/// Phase 1 (Orient): snapshot of current brain counts, window, and essence.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ConsolidateOrient {
    /// Count of live, unexpired, non-superseded visible facts.
    pub live_facts: usize,
    /// Total archived logical turns across visible threads.
    pub live_turns: usize,
    /// Archived non-marker (real text) logical turns.
    pub real_turns: usize,
    /// Number of threads with unconsolidated real turns in the window.
    pub threads_in_window: usize,
    /// Optional unix-second lower bound applied to turn timestamps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since_ts: Option<i64>,
    /// Compact project-essence preview when project essence exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_essence_preview: Option<String>,
}

/// One thread with unconsolidated non-marker turns in the window.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ConsolidateThreadCandidate {
    /// Thread identifier.
    pub thread_id: String,
    /// Count of unconsolidated non-marker turns in this thread.
    pub unconsolidated_turns: usize,
    /// Earliest unconsolidated `_mnemo.seq` in this thread.
    pub from_seq: u64,
    /// Latest unconsolidated `_mnemo.seq` in this thread.
    pub to_seq: u64,
    /// Latest turn creation timestamp (unix seconds).
    pub last_ts: i64,
    /// Up to 3 compact sample snippets from recent unconsolidated turns.
    pub sample_snippets: Vec<String>,
}

/// Phase 2 (Gather): candidate threads, near-duplicates, and stale records.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ConsolidateGather {
    /// Threads containing unconsolidated non-marker turns in the window.
    pub thread_candidates: Vec<ConsolidateThreadCandidate>,
    /// Near-duplicate live fact pairs from [`Mnemo::find_duplicates`].
    pub duplicate_pairs: Vec<DuplicatePair>,
    /// Stale, expired, unkeyed-old, and git-drifted items in visibility scope.
    pub stale_items: Vec<ConsolidateStaleItem>,
}

/// Compact serializable view of a stale / expired / ref-drifted record.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ConsolidateStaleItem {
    /// Record ULID.
    pub id: Ulid,
    /// Reason / kind label (e.g. `expired`, `ref modified (src/lib.rs)`).
    pub what: String,
    /// Unix timestamp when the record became stale.
    pub since: i64,
    /// First-line summary text.
    pub text: String,
    /// Optional owner / recipient / author label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whose: Option<String>,
    /// Record visibility level (`public`, `team`, or `private`).
    pub visibility: String,
}

/// Complete strictly read-only 4-phase consolidation packet.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct ConsolidatePacket {
    /// Phase 1 (Orient): current brain counts, window, and project essence.
    pub orient: ConsolidateOrient,
    /// Phase 2 (Gather): candidate threads, near-duplicates, and stale items.
    pub gather: ConsolidateGather,
    /// Phase 3 (Deltas): discrete keyed write recommendations.
    pub deltas: Vec<String>,
    /// Phase 4 (Verify): post-consolidation verification steps.
    pub verify: Vec<String>,
    /// True when candidate lists were trimmed to stay within `budget_bytes`.
    pub truncated: bool,
}

impl ConsolidatePacket {
    /// Render the 4-phase packet as compact Markdown bounded by `max_bytes`.
    pub fn render_markdown(&self, max_bytes: usize) -> String {
        let limit = if max_bytes == 0 {
            DEFAULT_CONSOLIDATE_BUDGET_BYTES
        } else {
            max_bytes
        };
        let mut out = String::with_capacity(limit.min(16_384));
        out.push_str("# Consolidation Packet (read-only prep — zero LLM API keys)\n\n");

        // Phase 1: Orient
        out.push_str("## 1. Orient\n");
        let window_str = match self.orient.since_ts {
            Some(ts) => format!("since {}", crate::memory::date_of(ts)),
            None => "all unconsolidated turns".to_string(),
        };
        out.push_str(&format!(
            "- Live facts: {} | Archived turns: {} ({} real text) | Candidate threads ({}): {}\n",
            self.orient.live_facts,
            self.orient.live_turns,
            self.orient.real_turns,
            window_str,
            self.orient.threads_in_window
        ));
        if let Some(ess) = &self.orient.project_essence_preview {
            let preview = clip_utf8_ellipsis(ess.trim(), (limit / 5).max(256));
            out.push_str("\n### Active project essence\n");
            out.push_str(&preview);
            out.push('\n');
        }

        // Phase 2: Gather
        out.push_str("\n## 2. Gather\n");
        out.push_str(&format!(
            "### Unconsolidated threads ({})\n",
            self.gather.thread_candidates.len()
        ));
        if self.gather.thread_candidates.is_empty() {
            out.push_str("- (none)\n");
        } else {
            for c in &self.gather.thread_candidates {
                let line = format!(
                    "- `{}`: {} real turn(s), seq {}..{} (last {})\n",
                    c.thread_id,
                    c.unconsolidated_turns,
                    c.from_seq,
                    c.to_seq,
                    crate::memory::date_of(c.last_ts)
                );
                if out.len() + line.len() + 512 > limit {
                    out.push_str("- ... (truncated to budget; rerun with larger --budget)\n");
                    break;
                }
                out.push_str(&line);
                for snip in &c.sample_snippets {
                    let sline = format!("    - {snip}\n");
                    if out.len() + sline.len() + 512 > limit {
                        break;
                    }
                    out.push_str(&sline);
                }
            }
        }

        out.push_str(&format!(
            "\n### Near-duplicate fact clusters ({})\n",
            self.gather.duplicate_pairs.len()
        ));
        if self.gather.duplicate_pairs.is_empty() {
            out.push_str("- (none)\n");
        } else {
            for p in &self.gather.duplicate_pairs {
                let line = format!(
                    "- keep `{}`{} <- supersede `{}` (cos={:.3}, jac={:.2}): {}\n",
                    p.keep_id,
                    p.keep_key
                        .as_deref()
                        .map(|k| format!(" [key:{k}]"))
                        .unwrap_or_default(),
                    p.duplicate_id,
                    p.cosine,
                    p.jaccard,
                    one_line_clipped(&p.keep_preview, 90)
                );
                if out.len() + line.len() + 384 > limit {
                    out.push_str("- ... (truncated to budget)\n");
                    break;
                }
                out.push_str(&line);
            }
        }

        out.push_str(&format!(
            "\n### Stale / expired / drifted facts ({})\n",
            self.gather.stale_items.len()
        ));
        if self.gather.stale_items.is_empty() {
            out.push_str("- (none)\n");
        } else {
            for s in &self.gather.stale_items {
                let line = format!(
                    "- `{}` [{}] since {}: {}\n",
                    s.id,
                    s.what,
                    crate::memory::date_of(s.since),
                    one_line_clipped(&s.text, 100)
                );
                if out.len() + line.len() + 256 > limit {
                    out.push_str("- ... (truncated to budget)\n");
                    break;
                }
                out.push_str(&line);
            }
        }

        // Phase 3: Deltas
        out.push_str("\n## 3. Deltas (discrete keyed writes — never rewrite blobs wholesale)\n");
        for d in &self.deltas {
            let line = format!("- {d}\n");
            if out.len() + line.len() + 160 > limit {
                break;
            }
            out.push_str(&line);
        }

        // Phase 4: Verify
        out.push_str("\n## 4. Verify\n");
        for v in &self.verify {
            let line = format!("- {v}\n");
            if out.len() + line.len() > limit {
                break;
            }
            out.push_str(&line);
        }

        clip_utf8_ellipsis(&out, limit)
    }
}

/// Parse a `_mnemo.source_turns` range string like `"10..24"`, `"10..=24"`, or `"10"`.
fn parse_turn_range(s: &str) -> Option<(u64, u64)> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once("..=") {
        let lo = a.trim().parse::<u64>().ok()?;
        let hi = b.trim().parse::<u64>().ok()?;
        return Some((lo.min(hi), lo.max(hi)));
    }
    if let Some((a, b)) = s.split_once("..") {
        let lo = a.trim().parse::<u64>().ok()?;
        let hi = b.trim().parse::<u64>().ok()?;
        return Some((lo.min(hi), lo.max(hi)));
    }
    let single = s.parse::<u64>().ok()?;
    Some((single, single))
}

impl Mnemo {
    /// v0.24.0 (`REV-012.1`, `REV-027.1`): gather a strictly read-only 4-phase
    /// consolidation packet (`Orient -> Gather -> Deltas -> Verify`).
    /// Never modifies the brain or bumps `wal_seq`.
    pub fn consolidate_candidates(
        &mut self,
        opts: &ConsolidateOptions,
    ) -> Result<ConsolidatePacket> {
        let budget = if opts.budget_bytes == 0 {
            DEFAULT_CONSOLIDATE_BUDGET_BYTES
        } else {
            opts.budget_bytes
        };
        let now = memory::now_secs();
        self.ensure_key_caches()?;

        // 1. Scan live facts for counts AND already-covered `(source_thread, source_turns)` provenance.
        let mut live_facts = 0usize;
        let mut covered_ranges: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
        let fact_entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_FACT && r.flags & ROW_SUPERSEDED == 0)
            })
            .cloned()
            .collect();
        for e in fact_entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now)
                || m.metadata.contains_key(MNEMO_META_KIND)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || is_manifest(&m)
                || crud::is_onboarding(&m)
            {
                continue;
            }
            if !opts.visibility.shows(&m) {
                continue;
            }
            live_facts += 1;
            if let Some(st) = m
                .metadata
                .get(crate::memory::MNEMO_META_SOURCE_THREAD)
                .and_then(Value::as_str)
            {
                if let Some(tr) = m
                    .metadata
                    .get(crate::memory::MNEMO_META_SOURCE_TURNS)
                    .and_then(Value::as_str)
                    .and_then(parse_turn_range)
                {
                    covered_ranges.entry(st.to_string()).or_default().push(tr);
                } else {
                    // Thread cited without turn range -> treat whole thread as referenced.
                    covered_ranges
                        .entry(st.to_string())
                        .or_default()
                        .push((0, u64::MAX));
                }
            }
        }

        // 2. Scan live turns for Orient counts and Gather unconsolidated thread candidates.
        let turn_entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| e.v9.is_none_or(|r| r.kind == ROW_KIND_TURN))
            .cloned()
            .collect();

        struct ThreadBucket {
            seqs: BTreeSet<u64>,
            last_ts: i64,
            snippets: Vec<(u64, String)>,
        }

        let mut live_turns_seen: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut real_turns_seen: BTreeSet<(String, u64)> = BTreeSet::new();
        let mut buckets: BTreeMap<String, ThreadBucket> = BTreeMap::new();

        for e in turn_entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now) || !opts.visibility.shows(&m) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            let Some(tid) = m.metadata.get(MNEMO_META_THREAD).and_then(Value::as_str) else {
                continue;
            };
            let seq = m
                .metadata
                .get(MNEMO_META_SEQ)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let is_marker = m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
                || crate::transcript::is_marker_only(&m.content);
            live_turns_seen.insert((tid.to_string(), seq));
            if is_marker {
                continue;
            }
            real_turns_seen.insert((tid.to_string(), seq));

            if let Some(cut) = opts.since {
                if m.created_at < cut {
                    continue;
                }
            }
            let already_covered = covered_ranges
                .get(tid)
                .is_some_and(|ranges| ranges.iter().any(|&(lo, hi)| seq >= lo && seq <= hi));
            if already_covered {
                continue;
            }

            let part = m
                .metadata
                .get(MNEMO_META_PART)
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let b = buckets
                .entry(tid.to_string())
                .or_insert_with(|| ThreadBucket {
                    seqs: BTreeSet::new(),
                    last_ts: m.created_at,
                    snippets: Vec::new(),
                });
            b.seqs.insert(seq);
            b.last_ts = b.last_ts.max(m.created_at);
            if part == 0 {
                let role = m
                    .metadata
                    .get(MNEMO_META_ROLE)
                    .and_then(Value::as_str)
                    .unwrap_or("turn");
                let preview = one_line_clipped(&m.content, 120);
                if !preview.is_empty() {
                    b.snippets.push((seq, format!("[#{seq} {role}] {preview}")));
                }
            }
        }

        let mut thread_candidates: Vec<ConsolidateThreadCandidate> = buckets
            .into_iter()
            .filter_map(|(thread_id, mut b)| {
                let &from_seq = b.seqs.first()?;
                let &to_seq = b.seqs.last()?;
                b.snippets.sort_by_key(|(s, _)| *s);
                let sample_snippets: Vec<String> = b
                    .snippets
                    .into_iter()
                    .rev()
                    .take(3)
                    .map(|(_, s)| s)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                Some(ConsolidateThreadCandidate {
                    thread_id,
                    unconsolidated_turns: b.seqs.len(),
                    from_seq,
                    to_seq,
                    last_ts: b.last_ts,
                    sample_snippets,
                })
            })
            .collect();
        thread_candidates.sort_by(|a, b| {
            b.last_ts
                .cmp(&a.last_ts)
                .then_with(|| a.thread_id.cmp(&b.thread_id))
        });

        let mut truncated = false;
        let max_threads = (budget / 512).clamp(3, 25);
        if thread_candidates.len() > max_threads {
            thread_candidates.truncate(max_threads);
            truncated = true;
        }

        // 3. Gather near-duplicates (respecting opts.visibility).
        let mut duplicate_pairs = self.find_duplicates(&DedupeOptions {
            visibility: opts.visibility,
            ..Default::default()
        })?;
        if duplicate_pairs.len() > 20 {
            duplicate_pairs.truncate(20);
            truncated = true;
        }

        // 4. Gather stale / expired / git-drifted items (respecting opts.visibility).
        let mut raw_stale = self.stale()?;
        raw_stale.extend(self.stale_unkeyed()?);
        raw_stale.extend(self.stale_expired()?);
        if let Some(dir) = opts.workdir.as_deref() {
            raw_stale.extend(self.stale_refs(dir)?);
        }
        raw_stale.retain(|s| opts.visibility.shows_level(&s.visibility));
        raw_stale.sort_by_key(|s| (s.since, s.id));
        if raw_stale.len() > 25 {
            raw_stale.truncate(25);
            truncated = true;
        }
        let stale_items: Vec<ConsolidateStaleItem> = raw_stale
            .into_iter()
            .map(|s| ConsolidateStaleItem {
                id: s.id,
                what: s.what,
                since: s.since,
                text: s.text,
                whose: s.whose,
                visibility: s.visibility,
            })
            .collect();

        // 5. Project essence preview (strictly read-only).
        let project_essence_preview = if self.about_essence()?.is_some() {
            Some(self.essence(EssenceScope::Project, (budget / 4).max(512))?)
        } else {
            None
        };

        // 6. Phase 3 (Deltas): discrete keyed guidance honoring Engineering Rules 1 & 2.
        let mut deltas = Vec::new();
        if let Some(first) = thread_candidates.first() {
            deltas.push(format!(
                "Inspect unconsolidated thread ranges with `thread_read` (e.g. thread `{}` seq {}..{}), then record durable decisions with `remember --key decision.<topic> --source-thread {} --source-turns {}..{}` — include rejected alternatives and rationale.",
                first.thread_id,
                first.from_seq,
                first.to_seq,
                first.thread_id,
                first.from_seq,
                first.to_seq
            ));
        } else {
            deltas.push(
                "No unconsolidated thread ranges in window; skip turn distillation.".to_string(),
            );
        }
        if !duplicate_pairs.is_empty() {
            deltas.push(format!(
                "Review {} near-duplicate fact pair(s) above and run `mnemo dedupe --apply` to supersede older unkeyed duplicates non-destructively.",
                duplicate_pairs.len()
            ));
        }
        if !stale_items.is_empty() {
            deltas.push(format!(
                "Review {} stale/expired/ref-drifted item(s): refresh keyed facts with `remember --key`, update `--ref`/`--review-by`, or retire obsolete unkeyed facts via `mnemo supersede`.",
                stale_items.len()
            ));
        }
        deltas.push(
            "Emit small discrete keyed deltas (`remember --key`, `essence add/resolve`) only; never rewrite stored blobs wholesale."
                .to_string(),
        );

        let verify = vec![
            "Run `mnemo recall --text \"<topic>\" --no-track` to confirm newly distilled keyed facts rank cleanly."
                .to_string(),
            "Run `mnemo stale` and `mnemo dedupe` (dry-run) to confirm stale/duplicate counts dropped."
                .to_string(),
            "Run `mnemo essence render --project` to verify current state/next/decisions remain crisp."
                .to_string(),
        ];

        let orient = ConsolidateOrient {
            live_facts,
            live_turns: live_turns_seen.len(),
            real_turns: real_turns_seen.len(),
            threads_in_window: thread_candidates.len(),
            since_ts: opts.since,
            project_essence_preview,
        };

        Ok(ConsolidatePacket {
            orient,
            gather: ConsolidateGather {
                thread_candidates,
                duplicate_pairs,
                stale_items,
            },
            deltas,
            verify,
            truncated,
        })
    }
}
