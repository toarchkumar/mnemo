//! v0.24.0 (`decision.vercel-supabase-ideas`, `REV-018.2`, backlog 4):
//! strictly read-only brain health checks (`mnemo doctor`, MCP `doctor` tool,
//! and MCP `doctor` prompt).
//!
//! Never modifies the brain (`wal_seq` untouched), never leaks `group_key`, and
//! never exposes unverified `SECURITY` finding titles or private record bodies.

use std::path::{Path, PathBuf};

use super::records::{
    ROW_KIND_COORDINATION, ROW_KIND_ESSENCE, ROW_KIND_FACT, ROW_KIND_TURN, ROW_SUPERSEDED,
};
use super::*;
use crate::VisibilitySet;

/// Age threshold (14 days) after which an untouched project essence
/// `state`/`next` section warns in `mnemo doctor` when newer live facts or
/// tasks exist (`REV-023.2`).
const ESSENCE_FRESHNESS_WARN_SECS: i64 = 14 * 86_400;

/// Severity of an individual check or overall [`DoctorReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorStatus {
    /// Check passed cleanly.
    Ok,
    /// Non-fatal maintenance or hygiene warning.
    Warn,
    /// Actionable integrity, conflict, or security hygiene issue.
    Issue,
}

impl DoctorStatus {
    /// Short lowercase label (`"ok"`, `"warn"`, `"issue"`).
    pub fn as_str(self) -> &'static str {
        match self {
            DoctorStatus::Ok => "ok",
            DoctorStatus::Warn => "warn",
            DoctorStatus::Issue => "issue",
        }
    }
}

/// One diagnostic check row in [`DoctorReport`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct DoctorCheck {
    /// Machine-readable check identifier (`storage`, `stale`, `conflicts`,
    /// `duplicates`, `findings`, `marker_turns`, `essence_freshness`,
    /// `git_hygiene`, `binary_freshness`).
    pub id: String,
    /// Plain severity (`ok`, `warn`, `issue`).
    pub status: DoctorStatus,
    /// Numeric count relevant to the check.
    pub count: usize,
    /// Plain-English summary of what was found.
    pub summary: String,
    /// Actionable follow-up command when `status != Ok`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
}

impl DoctorCheck {
    /// Construct a diagnostic check row (for session-level checks such as
    /// attached brains in `v0.25.0`).
    pub fn new(
        id: impl Into<String>,
        status: DoctorStatus,
        count: usize,
        summary: impl Into<String>,
        action: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            status,
            count,
            summary: summary.into(),
            action,
        }
    }
}

/// Options controlling [`Mnemo::doctor`].
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct DoctorOptions {
    /// When `true`, also decrypt and verify every live page (`Mnemo::verify_report`).
    pub verify: bool,
    /// Working directory for git-anchored stale ref checks and git security
    /// hygiene checks (`git ls-files`); gracefully skipped if `None` or not in
    /// a git repository.
    pub workdir: Option<PathBuf>,
    /// Optional explicit installed-binary path to compare against the running
    /// executable (`current_exe()`). Defaults to `~/.local/bin/mnemo` when
    /// present.
    pub installed_binary_hint: Option<PathBuf>,
}

impl DoctorOptions {
    /// Enable full page decryption verification (`--verify`).
    pub fn verify(mut self, v: bool) -> Self {
        self.verify = v;
        self
    }

    /// Set the working directory used for git ref staleness and git hygiene.
    pub fn workdir(mut self, dir: Option<PathBuf>) -> Self {
        self.workdir = dir;
        self
    }

    /// Override the installed binary path checked for staleness.
    pub fn installed_binary_hint(mut self, p: Option<PathBuf>) -> Self {
        self.installed_binary_hint = p;
        self
    }
}

/// Strictly read-only diagnostic report returned by [`Mnemo::doctor`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct DoctorReport {
    /// Worst severity across all checks (`ok`, `warn`, or `issue`).
    pub status: DoctorStatus,
    /// File format version (current: `9`).
    pub format_version: u32,
    /// Total live memories in the catalog.
    pub live_memories: usize,
    /// Number of retained snapshots.
    pub snapshots: usize,
    /// Number of verified records when `DoctorOptions::verify` was `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_records: Option<usize>,
    /// Ordered list of diagnostic checks.
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    /// Construct an empty report when the primary brain is unbound and only
    /// attached brains are being inspected (`v0.25.0`, `REV-029.3`).
    pub fn unbound() -> Self {
        Self {
            status: DoctorStatus::Ok,
            format_version: 0,
            live_memories: 0,
            snapshots: 0,
            verified_records: None,
            checks: Vec::new(),
        }
    }

    /// Append a diagnostic check and promote overall [`Self::status`] if the
    /// appended check has higher severity.
    pub fn push_check(&mut self, check: DoctorCheck) {
        if check.status > self.status {
            self.status = check.status;
        }
        self.checks.push(check);
    }

    /// Render the doctor report as plain Markdown (suitable for MCP prompts or
    /// non-TTY output).
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "# Brain Doctor — status: {} (v{}, {} live memories, {} snapshots)\n\n",
            self.status.as_str(),
            self.format_version,
            self.live_memories,
            self.snapshots
        ));
        for c in &self.checks {
            out.push_str(&format!(
                "- [{}] **{}**: {}",
                c.status.as_str(),
                c.id,
                c.summary
            ));
            if let Some(act) = &c.action {
                out.push_str(&format!(" -> `{act}`"));
            }
            out.push('\n');
        }
        out
    }
}

impl Mnemo {
    /// v0.24.0 (`decision.vercel-supabase-ideas`, `REV-018.2`): run strictly
    /// read-only health, curation, and hygiene checks on this brain.
    pub fn doctor(&mut self, opts: &DoctorOptions) -> Result<DoctorReport> {
        let summary = self.stats_summary();
        let format_version = u32::from(summary.format_version);
        let live_memories = summary.memories;
        let snapshots = self.snapshots().len();

        let mut checks = Vec::with_capacity(9);

        // (a) Brain header / format / snapshots (+ optional full page & index verify).
        let mut verified_records = None;
        if opts.verify {
            match self.verify_report() {
                Ok(vr) => {
                    verified_records = Some(vr.records);
                    let mut st = if format_version < 9 || vr.zero_vector_memories > 0 {
                        DoctorStatus::Warn
                    } else {
                        DoctorStatus::Ok
                    };
                    let mut action = if format_version < 9 || vr.zero_vector_memories > 0 {
                        Some("mnemo compact".to_string())
                    } else {
                        None
                    };
                    let mut extra = if vr.zero_vector_memories > 0 {
                        format!(", {} legacy all-zero vector(s)", vr.zero_vector_memories)
                    } else {
                        String::new()
                    };
                    // RB-024.4: also verify any persisted ANN index on `--verify`.
                    match self.verify_index() {
                        Ok(IndexCheck::Ok {
                            vectors,
                            delta_runs,
                        }) => {
                            extra.push_str(&format!(
                                "; ANN index ok ({vectors} vector(s), {delta_runs} delta run(s))"
                            ));
                        }
                        Ok(IndexCheck::Damaged(reason)) => {
                            st = DoctorStatus::Warn;
                            action = Some("mnemo index --rebuild".to_string());
                            extra.push_str(&format!("; ANN index damaged ({reason})"));
                        }
                        Ok(IndexCheck::None | IndexCheck::UnknownLayout(_)) => {}
                        Err(e) => {
                            st = DoctorStatus::Warn;
                            action = Some("mnemo index --rebuild".to_string());
                            extra.push_str(&format!("; ANN index check failed ({e})"));
                        }
                    }
                    checks.push(DoctorCheck {
                        id: "storage".into(),
                        status: st,
                        count: vr.records,
                        summary: format!(
                            "format v{format_version}, {live_memories} live memories, {snapshots} snapshot(s); verified {} record(s){extra}",
                            vr.records
                        ),
                        action,
                    });
                }
                Err(e) => {
                    checks.push(DoctorCheck {
                        id: "storage".into(),
                        status: DoctorStatus::Issue,
                        count: 1,
                        summary: format!("full page verification failed: {e}"),
                        action: Some("mnemo verify".into()),
                    });
                }
            }
        } else {
            let (st, action) = if format_version < 9 {
                (DoctorStatus::Warn, Some("mnemo compact".to_string()))
            } else {
                (DoctorStatus::Ok, None)
            };
            checks.push(DoctorCheck {
                id: "storage".into(),
                status: st,
                count: live_memories,
                summary: format!(
                    "format v{format_version}, {live_memories} live memories, {snapshots} snapshot(s) (pass --verify for full page decrypt check)"
                ),
                action,
            });
        }

        // (b) Stale, expired, and git-drifted --ref facts.
        let mut stale_rows = self.stale()?;
        stale_rows.extend(self.stale_unkeyed()?);
        stale_rows.extend(self.stale_expired()?);
        if let Some(dir) = opts.workdir.as_deref() {
            stale_rows.extend(self.stale_refs(dir)?);
        }
        stale_rows.retain(|r| VisibilitySet::DEFAULT.shows_level(&r.visibility));
        let stale_n = stale_rows.len();
        checks.push(DoctorCheck {
            id: "stale".into(),
            status: if stale_n == 0 {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Warn
            },
            count: stale_n,
            summary: if stale_n == 0 {
                "no stale, expired, or ref-drifted records".into()
            } else {
                format!("{stale_n} stale, expired, or ref-drifted record(s)")
            },
            action: (stale_n > 0).then(|| "mnemo stale".into()),
        });

        // (c) Unresolved merge conflicts (count only; never leaks private bodies).
        let conflict_n = self.count_merge_conflicts()?;
        checks.push(DoctorCheck {
            id: "conflicts".into(),
            status: if conflict_n == 0 {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Issue
            },
            count: conflict_n,
            summary: if conflict_n == 0 {
                "no unresolved merge conflicts".into()
            } else {
                format!("{conflict_n} unresolved merge conflict record(s)")
            },
            action: (conflict_n > 0).then(|| "mnemo list --format json".into()),
        });

        // (d) Near-duplicate fact clusters (public + team visibility only).
        let dups = self.find_duplicates(&DedupeOptions {
            visibility: VisibilitySet::DEFAULT,
            ..Default::default()
        })?;
        let dup_n = dups.len();
        checks.push(DoctorCheck {
            id: "duplicates".into(),
            status: if dup_n == 0 {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Warn
            },
            count: dup_n,
            summary: if dup_n == 0 {
                "no near-duplicate live fact pairs detected".into()
            } else {
                format!("{dup_n} near-duplicate live fact pair(s) ready for review")
            },
            action: (dup_n > 0).then(|| "mnemo dedupe".into()),
        });

        // (e) Unverified accepted findings — count ONLY (strict privacy for
        // unverified SECURITY findings: never leak finding titles/bodies).
        let accepted_findings = self.findings(&FindingFilter {
            status: Some("accepted".into()),
            ..Default::default()
        })?;
        let findings_n = accepted_findings.len();
        checks.push(DoctorCheck {
            id: "findings".into(),
            status: if findings_n == 0 {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Warn
            },
            count: findings_n,
            summary: if findings_n == 0 {
                "no accepted findings awaiting verification".into()
            } else {
                format!("{findings_n} accepted finding(s) awaiting verification")
            },
            action: (findings_n > 0).then(|| "mnemo finding list --status accepted".into()),
        });

        // (f) Marker-only turn bloat count & estimated vector bytes.
        let (total_turns, marker_turns, est_vec_bytes) = self.count_marker_turn_bloat()?;
        let marker_warn = marker_turns > 10 || (total_turns > 0 && marker_turns * 4 > total_turns);
        checks.push(DoctorCheck {
            id: "marker_turns".into(),
            status: if marker_warn {
                DoctorStatus::Warn
            } else {
                DoctorStatus::Ok
            },
            count: marker_turns,
            summary: if marker_turns == 0 {
                format!("{total_turns} archived turn(s), 0 marker-only turns")
            } else {
                format!(
                    "{marker_turns}/{total_turns} archived turn(s) are marker-only (~{est_vec_bytes} vector bytes)"
                )
            },
            action: marker_warn.then(|| "mnemo compact".into()),
        });

        // (f2) v0.26.0 (`REV-023.2`): warn when project essence state/next is
        // >14 days old while newer live facts or tasks exist.
        checks.push(self.check_essence_freshness()?);

        // (f3) v0.28.0 (`REV-036.2`): inside-brain privacy policy conflict and
        // live-memory audit (never echoing matched secrets/PII).
        checks.push(self.check_privacy_policy(opts.workdir.as_deref())?);

        // (f4) v0.28.0 (`REV-034.3`, `REV-036.3`): pinned invariant bloat check
        // (> 4 KiB warn, > 8 KiB issue) with per-scope byte breakdown.
        checks.push(self.check_pinned_bloat()?);

        // (f5) v0.28.0 (`REV-034.3`, `REV-036.3`): canonical external link drift
        // (64 KiB stream-hash only when (size, mtime) changed and <= 50 MiB).
        checks.push(self.check_canonical_links(opts.workdir.as_deref())?);

        // (g) Git security hygiene: warn when sensitive local files are tracked.
        checks.push(check_git_hygiene(opts.workdir.as_deref()));

        // (h) Stale running binary notice (when detectable).
        checks.push(check_binary_freshness(
            opts.installed_binary_hint.as_deref(),
        ));

        let status = checks
            .iter()
            .map(|c| c.status)
            .max()
            .unwrap_or(DoctorStatus::Ok);

        Ok(DoctorReport {
            status,
            format_version,
            live_memories,
            snapshots,
            verified_records,
            checks,
        })
    }

    /// v0.28.0 (`REV-036.2`): inspect inside-brain `policy.privacy`, flag any
    /// unresolved sync/merge conflict as `Issue` (fail-closed strictest union
    /// active), and audit existing live memories against active policy/ignore
    /// rules (never echoing matched secret/PII text).
    fn check_privacy_policy(&mut self, workdir: Option<&Path>) -> Result<DoctorCheck> {
        let prev_root = self.workspace_root.clone();
        if self.workspace_root.is_none() {
            if let Some(wd) = workdir {
                self.workspace_root = Some(wd.to_path_buf());
            }
        }
        let res = (|| -> Result<DoctorCheck> {
            let (policy, has_conflict) = self.privacy_policy_report()?;
            let ws_ignore = match self.workspace_root.as_deref() {
                Some(root) => crate::policy::MnemoIgnore::load_root(root),
                None => crate::policy::MnemoIgnore::default(),
            };
            if has_conflict {
                return Ok(DoctorCheck {
                    id: "policy".into(),
                    status: DoctorStatus::Issue,
                    count: 1,
                    summary: "unresolved sync/merge conflict on policy.privacy (enforcing fail-closed strictest union until resolved)".into(),
                    action: Some("mnemo policy show && mnemo policy set ...".into()),
                });
            }
            let (text_hits, ignore_hits) = self.audit_policy_violations(&policy)?;
            let total_hits = text_hits + ignore_hits;
            if total_hits > 0 {
                return Ok(DoctorCheck {
                    id: "policy".into(),
                    status: DoctorStatus::Warn,
                    count: total_hits,
                    summary: format!(
                        "{text_hits} live memory record(s) match active secret/PII/pattern rules and {ignore_hits} reference ignored paths (run `mnemo policy show` to review)"
                    ),
                    action: Some("mnemo policy show".into()),
                });
            }
            let summary = if policy.is_empty() && ws_ignore.is_empty() {
                "no inside-brain privacy policy or workspace .mnemoignore active".into()
            } else {
                format!(
                    "secrets={}, pii={}, custom={} ({}), ignore={} (+{} workspace), protect.read_only={}; 0 live audit hits",
                    policy.secrets.as_str(),
                    policy.pii.as_str(),
                    policy.custom_mode.as_str(),
                    policy.custom_patterns.len(),
                    policy.ignore.len(),
                    ws_ignore.rules.len(),
                    policy.protect_read_only.len(),
                )
            };
            Ok(DoctorCheck {
                id: "policy".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary,
                action: None,
            })
        })();
        self.workspace_root = prev_root;
        res
    }

    /// v0.28.0 (`REV-034.3`, `REV-036.3`): check pinned invariant total size
    /// (`> 4 KiB` warn, `> 8 KiB` issue) with per-scope byte breakdown.
    fn check_pinned_bloat(&mut self) -> Result<DoctorCheck> {
        let rep = self.pinned_overview(crate::memory::VisibilitySet::DEFAULT)?;
        if rep.items.is_empty() {
            return Ok(DoctorCheck {
                id: "pinned".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: "0 pinned invariants".into(),
                action: None,
            });
        }
        let breakdown: Vec<String> = rep
            .scopes
            .iter()
            .map(|s| {
                let name = s.scope.as_deref().unwrap_or("default");
                format!("{name}={} B ({})", s.bytes, s.count)
            })
            .collect();
        let (status, action) = if rep.total_bytes > super::pinned::PINNED_ISSUE_BYTES {
            (
                DoctorStatus::Issue,
                Some("mnemo pinned --unlimited (trim or split into --pin-scope groups)".into()),
            )
        } else if rep.total_bytes > super::pinned::PINNED_WARN_BYTES {
            (
                DoctorStatus::Warn,
                Some("mnemo pinned --unlimited (consider splitting or unpinning)".into()),
            )
        } else {
            (DoctorStatus::Ok, None)
        };
        Ok(DoctorCheck {
            id: "pinned".into(),
            status,
            count: rep.items.len(),
            summary: format!(
                "{} pinned invariant(s), {} bytes total [{}]",
                rep.items.len(),
                rep.total_bytes,
                breakdown.join(", ")
            ),
            action,
        })
    }

    /// v0.28.0 (`REV-034.3`, `REV-036.3`): verify canonical external file links
    /// (stream-hashing 64 KiB chunks ONLY when `(size, mtime)` changed and
    /// `<= 50 MiB`; reporting `stat-checked (>50 MiB)` cleanly for larger files).
    fn check_canonical_links(&mut self, workdir: Option<&Path>) -> Result<DoctorCheck> {
        let prev_root = self.workspace_root.clone();
        if self.workspace_root.is_none() {
            if let Some(wd) = workdir {
                self.workspace_root = Some(wd.to_path_buf());
            }
        }
        let res = (|| -> Result<DoctorCheck> {
            let checks = self.canonical_links_verify()?;
            if checks.is_empty() {
                return Ok(DoctorCheck {
                    id: "canonical_links".into(),
                    status: DoctorStatus::Ok,
                    count: 0,
                    summary: "0 canonical external links".into(),
                    action: None,
                });
            }
            let mut missing = 0usize;
            let mut changed_hash = 0usize;
            let mut changed_large = 0usize;
            let mut blocked = 0usize;
            for c in &checks {
                match c.state {
                    super::links::CanonicalLinkVerifyState::Ok => {}
                    super::links::CanonicalLinkVerifyState::Missing => missing += 1,
                    super::links::CanonicalLinkVerifyState::ChangedHash { .. } => changed_hash += 1,
                    super::links::CanonicalLinkVerifyState::StatChangedLarge { .. } => {
                        changed_large += 1
                    }
                    super::links::CanonicalLinkVerifyState::Blocked { .. } => blocked += 1,
                }
            }
            let drifted = missing + changed_hash + changed_large + blocked;
            if drifted > 0 {
                let mut parts = Vec::new();
                if blocked > 0 {
                    parts.push(format!("{blocked} blocked (symlink/ignored/escaped)"));
                }
                if missing > 0 {
                    parts.push(format!("{missing} missing"));
                }
                if changed_hash > 0 {
                    parts.push(format!("{changed_hash} changed (sha256)"));
                }
                if changed_large > 0 {
                    parts.push(format!("{changed_large} stat-checked (>50 MiB)"));
                }
                return Ok(DoctorCheck {
                    id: "canonical_links".into(),
                    status: if blocked > 0 {
                        DoctorStatus::Issue
                    } else {
                        DoctorStatus::Warn
                    },
                    count: drifted,
                    summary: format!(
                        "{drifted}/{} canonical external link(s) drifted: {}",
                        checks.len(),
                        parts.join(", ")
                    ),
                    action: Some("mnemo link list && mnemo stale".into()),
                });
            }
            Ok(DoctorCheck {
                id: "canonical_links".into(),
                status: DoctorStatus::Ok,
                count: checks.len(),
                summary: format!("{} canonical external link(s) ok", checks.len()),
                action: None,
            })
        })();
        self.workspace_root = prev_root;
        res
    }

    fn count_merge_conflicts(&mut self) -> Result<usize> {
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .cloned()
            .collect();
        let mut count = 0usize;
        for e in entries {
            let m = self.read_memory_meta(&e)?;
            if crate::memory::is_merge_conflict(&m) {
                count += 1;
            }
        }
        Ok(count)
    }

    fn count_marker_turn_bloat(&mut self) -> Result<(usize, usize, usize)> {
        let now = memory::now_secs();
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| e.v9.is_none_or(|r| r.kind == ROW_KIND_TURN))
            .cloned()
            .collect();
        let mut total_turns = 0usize;
        let mut marker_turns = 0usize;
        for e in entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now) {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) != Some(MNEMO_META_KIND_TURN)
            {
                continue;
            }
            total_turns += 1;
            if m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
                || crate::transcript::is_marker_only(&m.content)
            {
                marker_turns += 1;
            }
        }
        let bytes_per_dim = if self.is_v9() && !self.float_vectors() {
            2
        } else {
            4
        };
        let est_vec_bytes = marker_turns
            .saturating_mul(self.dimensions)
            .saturating_mul(bytes_per_dim);
        Ok((total_turns, marker_turns, est_vec_bytes))
    }

    /// Strictly read-only `essence_freshness` check (`REV-023.2`): warns when
    /// project essence `state`/`next` items exist and have not been updated in
    /// >14 days while newer live facts or tasks exist.
    fn check_essence_freshness(&mut self) -> Result<DoctorCheck> {
        let now = memory::now_secs();
        let essence_entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| r.kind == ROW_KIND_ESSENCE && (r.flags & ROW_SUPERSEDED == 0))
            })
            .cloned()
            .collect();

        let mut latest_essence_ts: Option<i64> = None;
        for e in essence_entries {
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || m.metadata.contains_key(MNEMO_META_INVALID_AT)
            {
                continue;
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str)
                != Some(MNEMO_META_KIND_ESSENCE)
            {
                continue;
            }
            // Project-scoped essence records omit `_mnemo.thread`.
            if m.metadata.contains_key(MNEMO_META_THREAD) {
                continue;
            }
            let section = m.metadata.get(MNEMO_META_SECTION).and_then(Value::as_str);
            if !matches!(section, Some("state" | "next")) {
                continue;
            }
            let ts = m
                .metadata
                .get(MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(m.created_at);
            latest_essence_ts = Some(latest_essence_ts.map_or(ts, |prev| prev.max(ts)));
        }

        let Some(latest_ts) = latest_essence_ts else {
            return Ok(DoctorCheck {
                id: "essence_freshness".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: "no project essence state/next items".into(),
                action: None,
            });
        };

        let age_secs = now.saturating_sub(latest_ts);
        let age_days = age_secs / 86_400;
        if age_secs <= ESSENCE_FRESHNESS_WARN_SECS {
            return Ok(DoctorCheck {
                id: "essence_freshness".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: format!("project essence state/next updated {age_days}d ago"),
                action: None,
            });
        }

        // Check whether newer live facts or tasks exist since `latest_ts`.
        let activity_entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .filter(|e| {
                e.v9.is_none_or(|r| {
                    (r.kind == ROW_KIND_FACT || r.kind == ROW_KIND_COORDINATION)
                        && (r.flags & ROW_SUPERSEDED == 0)
                })
            })
            .cloned()
            .collect();

        let mut newer_count = 0usize;
        for e in activity_entries {
            if self.superseded.as_ref().is_some_and(|s| s.contains(&e.id)) {
                continue;
            }
            let m = self.read_memory_meta(&e)?;
            if m.is_expired(now)
                || m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY)
                || m.metadata.contains_key(MNEMO_META_INVALID_AT)
            {
                continue;
            }
            if m.metadata
                .get("scaffold")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            let is_fact_or_task = match m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) {
                None => true,
                Some("task") => true,
                Some(_) => false,
            };
            if !is_fact_or_task {
                continue;
            }
            let ts = m
                .metadata
                .get(MNEMO_META_UPDATED_AT)
                .and_then(Value::as_i64)
                .unwrap_or(m.created_at);
            if ts > latest_ts {
                newer_count += 1;
            }
        }

        if newer_count > 0 {
            Ok(DoctorCheck {
                id: "essence_freshness".into(),
                status: DoctorStatus::Warn,
                count: newer_count,
                summary: format!(
                    "project essence state/next last updated {age_days}d ago while {newer_count} newer live fact(s)/task(s) exist"
                ),
                action: Some("mnemo essence render --project".into()),
            })
        } else {
            Ok(DoctorCheck {
                id: "essence_freshness".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: format!(
                    "project essence state/next last updated {age_days}d ago (no newer live facts or tasks)"
                ),
                action: None,
            })
        }
    }
}

fn check_git_hygiene(workdir: Option<&Path>) -> DoctorCheck {
    let Some(dir) = workdir else {
        return DoctorCheck {
            id: "git_hygiene".into(),
            status: DoctorStatus::Ok,
            count: 0,
            summary: "skipped (no working directory)".into(),
            action: None,
        };
    };
    let toplevel = match std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
    {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() {
                return DoctorCheck {
                    id: "git_hygiene".into(),
                    status: DoctorStatus::Ok,
                    count: 0,
                    summary: "skipped (not in a git repository)".into(),
                    action: None,
                };
            }
            PathBuf::from(s)
        }
        _ => {
            return DoctorCheck {
                id: "git_hygiene".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: "skipped (not in a git repository)".into(),
                action: None,
            };
        }
    };

    let output = match std::process::Command::new("git")
        .arg("-C")
        .arg(&toplevel)
        .args(["ls-files", "-z"])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => {
            return DoctorCheck {
                id: "git_hygiene".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: "skipped (could not run git ls-files)".into(),
                action: None,
            };
        }
    };

    let mut flagged: Vec<String> = Vec::new();
    let mut tracked_attach_configs: Vec<String> = Vec::new();
    for raw in output.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(raw).replace('\\', "/");
        // v0.25.0 (`fact.doctor-git-hygiene-fixtures`): carve out committed
        // test fixtures under `tests/fixtures/**/*.mnemo` or
        // `**/tests/fixtures/**/*.mnemo` while keeping all other tracked
        // `*.mnemo` files flagged.
        let is_test_fixture_mnemo = path.ends_with(".mnemo")
            && (path.starts_with("tests/fixtures/") || path.contains("/tests/fixtures/"));
        let is_sensitive = path == ".claude/settings.local.json"
            || path.ends_with("/.claude/settings.local.json")
            || path == "MEMORY.md"
            || path.ends_with("/MEMORY.md")
            || (path.ends_with(".mnemo") && !is_test_fixture_mnemo);
        if is_sensitive {
            flagged.push(path);
            continue;
        }
        // v0.25.0 (`RB-025.4`): flag git-tracked MCP config files containing
        // machine-local `--attach` flags.
        let is_mcp_config = matches!(
            path.as_str(),
            ".mcp.json"
                | ".cursor/mcp.json"
                | ".vscode/mcp.json"
                | ".codex/config.toml"
                | ".gemini/settings.json"
                | ".devin/mcp_config.local.json"
                | ".devin/mcp.json"
                | ".agents/plugins/mnemo/mcp_config.json"
        ) || path.ends_with("/.mcp.json")
            || path.ends_with("/.cursor/mcp.json")
            || path.ends_with("/.vscode/mcp.json")
            || path.ends_with("/.codex/config.toml")
            || path.ends_with("/.gemini/settings.json")
            || path.ends_with("/.devin/mcp_config.local.json")
            || path.ends_with("/.devin/mcp.json")
            || path.ends_with("/.agents/plugins/mnemo/mcp_config.json");
        if is_mcp_config {
            let full = toplevel.join(&path);
            if let Ok(bytes) = std::fs::read(&full) {
                let capped = &bytes[..bytes.len().min(256 * 1024)];
                if String::from_utf8_lossy(capped).contains("--attach") {
                    tracked_attach_configs.push(path.clone());
                    flagged.push(path);
                }
            }
        }
    }

    if flagged.is_empty() {
        DoctorCheck {
            id: "git_hygiene".into(),
            status: DoctorStatus::Ok,
            count: 0,
            summary: "no sensitive local files (.claude/settings.local.json, MEMORY.md, *.mnemo, or tracked MCP configs with --attach) tracked in git".into(),
            action: None,
        }
    } else {
        let preview = flagged
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let extra = if flagged.len() > 4 {
            format!(" (+{} more)", flagged.len() - 4)
        } else {
            String::new()
        };
        let action = if tracked_attach_configs.contains(&flagged[0]) {
            format!(
                "remove --attach from tracked MCP config {} (use MNEMO_ATTACH or a local-only config)",
                flagged[0]
            )
        } else {
            format!("git rm --cached {} && add to .gitignore", flagged[0])
        };
        DoctorCheck {
            id: "git_hygiene".into(),
            status: DoctorStatus::Issue,
            count: flagged.len(),
            summary: format!(
                "{} sensitive local file(s) tracked in git: {preview}{extra}",
                flagged.len()
            ),
            action: Some(action),
        }
    }
}

fn check_binary_freshness(installed_hint: Option<&Path>) -> DoctorCheck {
    let running = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => {
            return DoctorCheck {
                id: "binary_freshness".into(),
                status: DoctorStatus::Ok,
                count: 0,
                summary: format!(
                    "running mnemo v{} (binary path unavailable)",
                    env!("CARGO_PKG_VERSION")
                ),
                action: None,
            };
        }
    };

    let installed = installed_hint.map(PathBuf::from).or_else(|| {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        let name = if cfg!(windows) { "mnemo.exe" } else { "mnemo" };
        let p = PathBuf::from(home).join(".local").join("bin").join(name);
        p.is_file().then_some(p)
    });

    let Some(inst) = installed else {
        return DoctorCheck {
            id: "binary_freshness".into(),
            status: DoctorStatus::Ok,
            count: 0,
            summary: format!("running mnemo v{}", env!("CARGO_PKG_VERSION")),
            action: None,
        };
    };

    let run_canon = std::fs::canonicalize(&running).unwrap_or_else(|_| running.clone());
    let inst_canon = std::fs::canonicalize(&inst).unwrap_or_else(|_| inst.clone());
    if run_canon == inst_canon {
        return DoctorCheck {
            id: "binary_freshness".into(),
            status: DoctorStatus::Ok,
            count: 0,
            summary: format!("running installed mnemo v{}", env!("CARGO_PKG_VERSION")),
            action: None,
        };
    }

    let run_meta = std::fs::metadata(&run_canon).ok();
    let inst_meta = std::fs::metadata(&inst_canon).ok();
    let differs = match (run_meta, inst_meta) {
        (Some(rm), Some(im)) => rm.len() != im.len() || rm.modified().ok() != im.modified().ok(),
        _ => false,
    };

    if differs {
        DoctorCheck {
            id: "binary_freshness".into(),
            status: DoctorStatus::Warn,
            count: 1,
            summary: format!(
                "running binary (v{}) differs from installed binary at {}",
                env!("CARGO_PKG_VERSION"),
                inst.display()
            ),
            action: Some("restart session or reinstall mnemo binary so PATH matches".into()),
        }
    } else {
        DoctorCheck {
            id: "binary_freshness".into(),
            status: DoctorStatus::Ok,
            count: 0,
            summary: format!(
                "running mnemo v{} (matches installed binary)",
                env!("CARGO_PKG_VERSION")
            ),
            action: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn essence_freshness_warns_only_when_stale_and_newer_facts_or_tasks_exist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doctor_essence.mnemo");
        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        let mut db = Mnemo::create(&path, "pw", cfg).unwrap();

        // Backdate a project-scoped `state` essence item to 20 days ago.
        let twenty_days_ago = memory::now_secs() - 20 * 86_400;
        let mut old_ess = Memory::new(
            "v0.25.0 shipped",
            MemoryType::Semantic,
            vec![0.5, 0.5, 0.5, 0.5],
        );
        old_ess.created_at = twenty_days_ago;
        old_ess.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_ESSENCE.into()),
        );
        old_ess
            .metadata
            .insert(MNEMO_META_SECTION.into(), Value::String("state".into()));
        old_ess.metadata.insert(
            MNEMO_META_UPDATED_AT.into(),
            Value::Number(twenty_days_ago.into()),
        );
        db.put(old_ess).unwrap();
        db.flush().unwrap();

        // Stale (>14d) with NO newer live facts/tasks -> Ok
        let r_idle = db.doctor(&DoctorOptions::default()).unwrap();
        let c_idle = r_idle
            .checks
            .iter()
            .find(|c| c.id == "essence_freshness")
            .unwrap();
        assert_eq!(c_idle.status, DoctorStatus::Ok);
        assert_eq!(c_idle.count, 0);

        // Add a newer live fact -> Warn!
        db.remember(Memory::new(
            "new architectural decision",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        ))
        .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
        let bytes_before = std::fs::read(&path).unwrap();
        let mut db = Mnemo::open_read_only(&path, "pw").unwrap();
        let r_warn = db.doctor(&DoctorOptions::default()).unwrap();
        db.close().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes_before);
        let c_warn = r_warn
            .checks
            .iter()
            .find(|c| c.id == "essence_freshness")
            .unwrap();
        assert_eq!(c_warn.status, DoctorStatus::Warn);
        assert_eq!(c_warn.count, 1);
        assert_eq!(
            c_warn.action.as_deref(),
            Some("mnemo essence render --project")
        );

        // Refresh project essence `next` -> back to Ok!
        let mut db = Mnemo::open(&path, "pw").unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::Next,
            "finish v0.26.0",
            None,
        )
        .unwrap();
        db.flush().unwrap();
        let r_fresh = db.doctor(&DoctorOptions::default()).unwrap();
        let c_fresh = r_fresh
            .checks
            .iter()
            .find(|c| c.id == "essence_freshness")
            .unwrap();
        assert_eq!(c_fresh.status, DoctorStatus::Ok);
    }
}
