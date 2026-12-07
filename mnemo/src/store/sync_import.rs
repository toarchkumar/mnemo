//! Incremental in-place `sync_import`, strictly read-only `sync_import_dry_run`,
//! `sync_folder`, and `sync_status` (`v0.22.0` step 3: `RB-021.3..5`,
//! `RB-021.7`, `REV-024.1..3`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ulid::Ulid;

use super::merge::older_delete_id;
use super::records::{
    clock_ahead_notice, fnv1a32, memory_type_code, ROW_KIND_COORDINATION, ROW_KIND_ONBOARDING,
    ROW_KIND_TURN,
};
use super::sync_ops::{
    path_contains_dot_git, sync_record_ver, validate_sync_dir, SyncExportOptions, SyncExportReport,
};
use super::*;
use crate::memory::{
    is_merge_conflict, MNEMO_META_KIND_FINDING, MNEMO_META_KIND_TASK, MNEMO_META_MERGE_SOURCE,
};
use crate::sync::core::merge_states;
use crate::sync::envelope::{
    open_envelope_bytes, peek_envelope_header, read_envelope_bounded, EnvelopeEmbedder,
    OpenedEnvelope,
};
use crate::sync::folder::{
    parse_envelope_filename, scan_group_dir, ConflictCopyWarning, FolderScan, PendingFileNotice,
    ScannedEnvelope,
};
use crate::sync::state::{
    compute_origin_hash, group_prefix, id_hex, PeerMeta, SyncOriginStatus, SyncState,
};
use crate::sync::{memories_from_state, state_from_memories, ProdHasher};

/// Rebuild an existing ANN index after an import touching at least this many
/// records so centroids/codebooks remain well-balanced (`sync.md` sec 7).
const SYNC_ANN_REBUILD_THRESHOLD: usize = 1024;

/// Options for [`Mnemo::sync_import`] and [`Mnemo::sync_import_dry_run`].
#[derive(Clone, Debug, Default)]
pub struct SyncImportOptions {
    /// Allow scanning/importing from a directory inside a git working tree
    /// (for a dedicated private git sync repo, `REV-024.2`). `.git/` internals
    /// are still unconditionally refused.
    pub allow_git_repo: bool,
    /// Optional clock timestamp (Unix ms) used for TTL/expiry rules during
    /// merge (defaults to system clock; primarily for deterministic tests).
    pub now_ms: Option<u64>,
}

/// Options for [`Mnemo::sync_folder`] (export, then import).
#[derive(Clone, Debug, Default)]
pub struct SyncFolderOptions {
    /// Export options (chunk sizing, `since`, `allow_git_repo`).
    pub export: SyncExportOptions,
    /// Import options (`allow_git_repo`, `now_ms`).
    pub import: SyncImportOptions,
}

/// A sequence-number gap that halted one peer's stream while other peers
/// proceeded (`spec.v0220` sec 5, `REV-024.2`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceGap {
    /// 32-char lowercase hex replica ID whose stream stopped.
    pub replica_id: String,
    /// Last known human-readable device label for this peer, if any.
    pub peer_label: Option<String>,
    /// The missing sequence number (`version_vector[replica_id] + 1`).
    pub expected_seq: u64,
    /// The first higher sequence number observed on disk.
    pub found_seq: u64,
    /// Matching Bucket B undownloaded/in-flight placeholder for `expected_seq`,
    /// if one was found in the folder (`REV-024.2`).
    pub matching_pending: Option<PendingFileNotice>,
}

/// One key whose concurrent local or peer live version survived a delete during
/// incremental import (`RB-021.4` item 3 — scoped to avoid false positives on
/// partial change sets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncKeptKey {
    /// Key owner (`None` for shared scope, `Some(agent)` for personal scope).
    pub owner: Option<String>,
    /// Key name.
    pub key: String,
    /// Live record ID that survived.
    pub kept_id: String,
    /// Tombstone target ID that was deleted.
    pub deleted_id: String,
}

/// Report returned by [`Mnemo::sync_import`] and [`Mnemo::sync_import_dry_run`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncImportReport {
    /// `true` when produced by [`Mnemo::sync_import_dry_run`] (no writes made).
    pub dry_run: bool,
    /// Source path (sync root directory or single `.mnsync` file).
    pub source: PathBuf,
    /// Number of peer envelopes newly applied (or ready to apply in dry-run).
    pub envelopes_applied: usize,
    /// Number of peer envelopes skipped because `seq <= version_vector[peer]`.
    pub skipped_applied: usize,
    /// Number of own-replica envelopes verified via `self_tags` and skipped.
    pub skipped_self: usize,
    /// Number of new records added to this brain.
    pub records_added: usize,
    /// Number of existing records updated in place.
    pub records_updated: usize,
    /// Number of local records removed (by incoming tombstones or deduplication).
    pub records_removed: usize,
    /// Number of newly flagged merge-conflict records in the merged slice.
    pub conflicts_detected: usize,
    /// Scoped `kept_keys` (`RB-021.4` item 3).
    pub kept_keys: Vec<SyncKeptKey>,
    /// Peers whose stream stopped at a missing sequence number (`spec.v0220` sec 5).
    pub gaps: Vec<SequenceGap>,
    /// Bucket B: undownloaded or in-flight files noticed in `<DIR>` (`REV-024.2`).
    pub pending_files: Vec<PendingFileNotice>,
    /// Bucket C: cloud-sync conflict copies warned about in `<DIR>` (`REV-024.2`).
    pub conflict_copies: Vec<ConflictCopyWarning>,
    /// Non-fatal notices (e.g. `HLC_AHEAD_NOTICE_MS` clock-ahead notice).
    pub notices: Vec<String>,
    /// Resulting version vector (32-char lowercase hex keys).
    pub version_vector: BTreeMap<String, u64>,
    /// Resulting peer label map (`replica_hex -> PeerMeta`).
    pub peer_labels: BTreeMap<String, PeerMeta>,
    /// Number of local slice records loaded (bounded-RSS diagnostic).
    pub local_slice_loaded: usize,
}

/// Combined report returned by [`Mnemo::sync_folder`] (export then import).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFolderReport {
    /// Export phase report.
    pub export: SyncExportReport,
    /// Import phase report.
    pub import: SyncImportReport,
}

/// Comprehensive, secret-free sync status report returned by
/// [`Mnemo::sync_status`] (`REV-024.1..3`, `RB-021.7`).
///
/// Never exposes `group_key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusReport {
    /// Schema version of `_mnemo.sync`.
    pub schema_version: u8,
    /// 32-char lowercase hex sync group ID.
    pub group_id: String,
    /// 16-char lowercase hex group directory prefix.
    pub group_prefix: String,
    /// 64-char lowercase hex HKDF-derived mailbox ID.
    pub mailbox_id: String,
    /// Active key epoch (`>= 1`).
    pub key_epoch: u32,
    /// 32-char lowercase hex local replica ID.
    pub replica_id: String,
    /// Optional human-readable device label for this replica.
    pub device_label: Option<String>,
    /// Highest sequence number exported by this replica.
    pub local_seq: u64,
    /// Local-only sticky sync directory, if configured (`REV-024.1`).
    pub default_dir: Option<String>,
    /// Peer version vector (32-char lowercase hex keys, `RB-021.7`).
    pub version_vector: BTreeMap<String, u64>,
    /// Cached peer device labels (`replica_hex -> PeerMeta`, `REV-024.3`).
    pub peer_labels: BTreeMap<String, PeerMeta>,
    /// Highest catalog generation scanned by the last export.
    pub export_cursor: u64,
    /// Number of unexported local syncable changes (plus unmaterialized
    /// markerless deleted catalog rows, `REV-024.3`).
    pub pending_changes: usize,
    /// Number of unresolved merge-conflict records in this brain (`REV-024.3`).
    pub conflict_count: usize,
    /// Copy/move origin binding status (`RB-021.5`, `REV-024.1`).
    pub origin_status: SyncOriginStatus,
    /// Proactive guidance banner when `origin_status != Bound` (`REV-024.1`).
    pub origin_notice: Option<String>,
    /// Sync root directory scanned for remote notices, if any.
    pub scanned_dir: Option<PathBuf>,
    /// Count of remote peer envelopes in `scanned_dir` ahead of `version_vector`.
    pub pending_remote_envelopes: usize,
    /// Bucket B: undownloaded or in-flight files noticed in `scanned_dir` (`REV-024.2`).
    pub pending_files: Vec<PendingFileNotice>,
    /// Bucket C: cloud-sync conflict copies warned about in `scanned_dir` (`REV-024.2`).
    pub conflict_copies: Vec<ConflictCopyWarning>,
    /// Sequence gaps observed in `scanned_dir`.
    pub gaps: Vec<SequenceGap>,
}

/// Prepared in-memory import plan produced without mutating `self`.
struct ImportPlan {
    source: PathBuf,
    envelopes_applied: usize,
    skipped_applied: usize,
    skipped_self: usize,
    local_slice: HashMap<u128, Memory>,
    merged_records: BTreeMap<u128, Memory>,
    records_added: usize,
    records_updated: usize,
    records_removed: usize,
    conflicts_detected: usize,
    kept_keys: Vec<SyncKeptKey>,
    gaps: Vec<SequenceGap>,
    pending_files: Vec<PendingFileNotice>,
    conflict_copies: Vec<ConflictCopyWarning>,
    notices: Vec<String>,
    max_imported_hlc: u64,
    next_state: SyncState,
    bound_on_import: bool,
}

impl Mnemo {
    /// Incrementally import ready `MNSYNC1` change-set envelopes from
    /// `path_or_dir` (or `default_dir` when `None`) in place, preserving all
    /// local PITR snapshots (`v0.22.0` step 3, `RB-021.3..5`, `REV-024.2..3`).
    ///
    /// Commits all record updates, deletions, index deltas, and `_mnemo.sync`
    /// (`version_vector`, `imported`, `peer_labels`) in **one atomic flush** so
    /// a failure leaves the brain and `version_vector` untouched.
    pub fn sync_import(
        &mut self,
        path_or_dir: Option<&Path>,
        opts: &SyncImportOptions,
    ) -> Result<SyncImportReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        if !self.is_v9() {
            return Err(MnemoError::Invalid(
                "sync import requires format v9: run `mnemo compact` on this brain first".into(),
            ));
        }
        let plan = self.plan_sync_import(path_or_dir, opts)?;
        let local_slice_loaded = plan.local_slice.len();

        let has_record_changes =
            (plan.records_added | plan.records_updated | plan.records_removed) != 0;

        if plan.envelopes_applied > 0 || plan.bound_on_import {
            // Collect IDs explicitly named by a live tombstone in merged_records.
            // Any removed record NOT named by a tombstone (e.g. a duplicate
            // tombstone dropped by keep_one_tombstone, a settled conflict copy,
            // or a deduplicated task/finding/manifest) must be purged from the
            // catalog base on flush so markerless-delete detection never
            // mistakes its `deleted = true` slot for a pre-v0.21 delete.
            let tombstoned_targets: HashSet<u128> = plan
                .merged_records
                .values()
                .filter(|m| is_tombstone(m))
                .filter_map(|m| ulid_at(m, MNEMO_META_TOMBSTONE_OF))
                .collect();

            // 1. Remove records eliminated by merge (tombstoned or deduplicated).
            for &id in plan.local_slice.keys() {
                if !plan.merged_records.contains_key(&id) {
                    self.remove_merged_out(id)?;
                    if !tombstoned_targets.contains(&id) {
                        self.purge_merged_ids.insert(id);
                        self.catalog_rewrite = true;
                    }
                }
            }

            // 2. Write only added or changed records in place (zero churn on unchanged).
            for (id, m) in &plan.merged_records {
                let unchanged = plan
                    .local_slice
                    .get(id)
                    .is_some_and(|old| same_memory_for_import(old, m));
                if !unchanged {
                    self.put_existing(m.clone())?;
                }
            }

            // 3. Advance self.hlc_last + HLC_AHEAD_NOTICE_MS (RB-021.4 item 5).
            if plan.max_imported_hlc > 0 {
                let now = self.hlc_now_ms();
                if plan.max_imported_hlc > now.saturating_add(HLC_AHEAD_NOTICE_MS)
                    && !self.hlc_clock.ahead_noted
                {
                    self.hlc_clock.ahead_noted = true;
                    self.notices
                        .push(clock_ahead_notice(plan.max_imported_hlc - now));
                }
                self.hlc_last = self.hlc_last.max(plan.max_imported_hlc);
            }

            // 4. Invalidate lazy handle caches if any records changed.
            if has_record_changes {
                self.key_index = None;
                self.superseded = None;
                self.layers = None;
                self.agent_set = None;
            }

            // 5. Rebuild ANN index on large imports (small imports updated incrementally).
            let touched = plan.records_added + plan.records_updated + plan.records_removed;
            if self.has_index() && touched >= SYNC_ANN_REBUILD_THRESHOLD && !self.is_empty() {
                self.build_index_with(IndexConfig::default())?;
            }

            // 6. Persist updated `_mnemo.sync` and commit atomically in ONE flush.
            self.write_sync_state(&plan.next_state)?;
            self.flush()?;
        }

        Ok(SyncImportReport {
            dry_run: false,
            source: plan.source,
            envelopes_applied: plan.envelopes_applied,
            skipped_applied: plan.skipped_applied,
            skipped_self: plan.skipped_self,
            records_added: plan.records_added,
            records_updated: plan.records_updated,
            records_removed: plan.records_removed,
            conflicts_detected: plan.conflicts_detected,
            kept_keys: plan.kept_keys,
            gaps: plan.gaps,
            pending_files: plan.pending_files,
            conflict_copies: plan.conflict_copies,
            notices: plan.notices,
            version_vector: plan.next_state.version_vector,
            peer_labels: plan.next_state.peer_labels,
            local_slice_loaded,
        })
    }

    /// Strictly read-only preview of [`Mnemo::sync_import`] (`RB-021.7`).
    ///
    /// Safe on handles opened with [`Mnemo::open_read_only_waiting`]: acquires
    /// no write lock, mutates no handle state, and burns no `wal_seq` lease.
    pub fn sync_import_dry_run(
        &mut self,
        path_or_dir: Option<&Path>,
        opts: &SyncImportOptions,
    ) -> Result<SyncImportReport> {
        if !self.is_v9() {
            return Err(MnemoError::Invalid(
                "sync import requires format v9: run `mnemo compact` on this brain first".into(),
            ));
        }
        let plan = self.plan_sync_import(path_or_dir, opts)?;
        let local_slice_loaded = plan.local_slice.len();
        Ok(SyncImportReport {
            dry_run: true,
            source: plan.source,
            envelopes_applied: plan.envelopes_applied,
            skipped_applied: plan.skipped_applied,
            skipped_self: plan.skipped_self,
            records_added: plan.records_added,
            records_updated: plan.records_updated,
            records_removed: plan.records_removed,
            conflicts_detected: plan.conflicts_detected,
            kept_keys: plan.kept_keys,
            gaps: plan.gaps,
            pending_files: plan.pending_files,
            conflict_copies: plan.conflict_copies,
            notices: plan.notices,
            version_vector: plan.next_state.version_vector,
            peer_labels: plan.next_state.peer_labels,
            local_slice_loaded,
        })
    }

    /// Run a full two-way folder sync: export local changes first, then import
    /// ready peer envelopes (`docs/design/sync.md` sec 11, `RB-021.5`).
    pub fn sync_folder(
        &mut self,
        dir: Option<&Path>,
        opts: &SyncFolderOptions,
    ) -> Result<SyncFolderReport> {
        let export = self.sync_export(dir, &opts.export)?;
        let import_opts = SyncImportOptions {
            allow_git_repo: opts.import.allow_git_repo || opts.export.allow_git_repo,
            now_ms: opts.import.now_ms,
        };
        let import = self.sync_import(Some(&export.dir), &import_opts)?;
        Ok(SyncFolderReport { export, import })
    }

    /// Read-only comprehensive sync status (`REV-024.1..3`, `RB-021.7`).
    ///
    /// Returns `Ok(None)` when sync has not been initialized on this brain.
    /// Never exposes `group_key`. Safe on read-only handles.
    pub fn sync_status(
        &mut self,
        dir: Option<&Path>,
        allow_git_repo: bool,
    ) -> Result<Option<SyncStatusReport>> {
        let Some(state) = self.read_sync_state()? else {
            return Ok(None);
        };
        let info = state.to_info(&self.path)?;
        let pending_changes = self.count_pending_changes_readonly(&state)?;
        let conflict_count = self.merge_conflicts()?.len();

        let origin_notice = match info.origin_status {
            SyncOriginStatus::Bound => None,
            SyncOriginStatus::Unbound => Some(
                "this replica is freshly cloned or merged and unbound; it will bind cleanly to \
                 this path on its first sync/export"
                    .to_string(),
            ),
            SyncOriginStatus::Mismatch => Some(format!(
                "copy/move detected: this brain's path or host changed since replica {} was \
                 bound. If you copied this file to a second machine or working copy, run \
                 `mnemo sync new-replica [--label <NAME>]`. If you moved or renamed the only \
                 copy, run `mnemo sync rebind`.",
                info.replica_id
            )),
        };

        // Optional remote folder inspection: explicit `dir` is validated strictly;
        // configured `default_dir` is scanned best-effort when present on disk.
        let scan_root = match dir {
            Some(d) => Some(validate_sync_dir(d, allow_git_repo)?),
            None => match &state.default_dir {
                Some(d) => {
                    let p = Path::new(d);
                    if p.exists() {
                        validate_sync_dir(p, allow_git_repo).ok()
                    } else {
                        None
                    }
                }
                None => None,
            },
        };

        let mut pending_remote_envelopes = 0usize;
        let mut pending_files = Vec::new();
        let mut conflict_copies = Vec::new();
        let mut gaps = Vec::new();

        if let Some(ref root) = scan_root {
            let group_dir = resolve_group_dir(root, &info.group_prefix);
            let scan = scan_group_dir(&group_dir)?;
            let self_hex = &info.replica_id;
            for (rep_hex, list) in &scan.by_replica {
                if rep_hex == self_hex {
                    continue;
                }
                let applied = state.version_vector.get(rep_hex).copied().unwrap_or(0);
                let mut expected = applied + 1;
                for env in list {
                    if env.seq <= applied {
                        continue;
                    }
                    if env.seq > expected {
                        let matching_pending = scan
                            .pending_files
                            .iter()
                            .find(|p| {
                                p.replica_id.as_deref() == Some(rep_hex.as_str())
                                    && p.seq == Some(expected)
                            })
                            .cloned();
                        gaps.push(SequenceGap {
                            replica_id: rep_hex.clone(),
                            peer_label: state
                                .peer_labels
                                .get(rep_hex)
                                .and_then(|m| m.label.clone()),
                            expected_seq: expected,
                            found_seq: env.seq,
                            matching_pending,
                        });
                        break;
                    }
                    pending_remote_envelopes += 1;
                    expected += 1;
                }
            }
            pending_files = scan.pending_files;
            conflict_copies = scan.conflict_copies;
        }

        Ok(Some(SyncStatusReport {
            schema_version: info.schema_version,
            group_id: info.group_id,
            group_prefix: info.group_prefix,
            mailbox_id: info.mailbox_id,
            key_epoch: info.key_epoch,
            replica_id: info.replica_id,
            device_label: info.device_label,
            local_seq: info.local_seq,
            default_dir: info.default_dir,
            version_vector: info.version_vector,
            peer_labels: info.peer_labels,
            export_cursor: info.export_cursor,
            pending_changes,
            conflict_count,
            origin_status: info.origin_status,
            origin_notice,
            scanned_dir: scan_root,
            pending_remote_envelopes,
            pending_files,
            conflict_copies,
            gaps,
        }))
    }

    /// Count unexported local syncable records plus unmaterialized markerless
    /// deleted catalog rows strictly read-only (`REV-024.3`).
    pub(super) fn count_pending_changes_readonly(&mut self, state: &SyncState) -> Result<usize> {
        let dirty_live = self.collect_export_records(state, false)?.len();
        let unmaterialized_deletes = self.count_markerless_deletes_readonly()?;
        Ok(dirty_live + unmaterialized_deletes)
    }

    fn count_markerless_deletes_readonly(&mut self) -> Result<usize> {
        let mut live_ids: HashSet<u128> = HashSet::new();
        let mut deleted_ids: BTreeSet<u128> = BTreeSet::new();
        let mut tomb_rows = Vec::new();
        for e in &self.catalog {
            if !e.deleted {
                live_ids.insert(e.id);
                let maybe_tomb = e.v9.is_none_or(|r| {
                    r.kind == ROW_KIND_COORDINATION
                        && r.memory_type == memory_type_code(MemoryType::Working)
                });
                if maybe_tomb {
                    tomb_rows.push(e.clone());
                }
            }
        }
        for e in &self.catalog {
            if e.deleted && !live_ids.contains(&e.id) {
                deleted_ids.insert(e.id);
            }
        }
        if deleted_ids.is_empty() {
            return Ok(0);
        }
        let mut named: HashSet<u128> = HashSet::new();
        for e in &tomb_rows {
            let m = self.read_memory(e)?;
            if is_tombstone(&m) {
                if let Some(t) = ulid_at(&m, MNEMO_META_TOMBSTONE_OF) {
                    named.insert(t);
                }
            }
        }
        let mut count = 0usize;
        for d in deleted_ids {
            if !named.contains(&d) && !live_ids.contains(&older_delete_id(d)) {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Remove a record eliminated by merge (tombstoned or deduplicated) in place
    /// without invoking `delete_inner`'s public-API tombstone/finding guards.
    fn remove_merged_out(&mut self, id_u: u128) -> Result<()> {
        let Some(idx) = self.index.get(id_u, &self.catalog) else {
            return Ok(());
        };
        if self.catalog[idx].deleted {
            return Ok(());
        }
        let entry = self.catalog[idx].clone();
        self.catalog[idx].deleted = true;
        self.dirty_catalog = true;
        self.touch(idx);
        if let (Some(stats), Some(r)) = (self.bm25.stats.as_mut(), entry.v9) {
            if r.doc != 0 {
                stats.remove(r.doc);
            }
        }
        if self.is_v9() {
            self.kill_record(idx, &entry);
            self.kill_vector(idx, &entry);
        } else {
            self.release_pages(entry.start_page, entry.page_count as u64);
        }
        if let Some(ann) = &mut self.ann {
            if ann.contains(id_u) {
                ann.remove(id_u);
                self.dirty_index = true;
                self.index_persist.changes += 1;
            }
        }
        Ok(())
    }

    /// Build a complete in-memory [`ImportPlan`] without mutating `self`.
    fn plan_sync_import(
        &mut self,
        path_or_dir: Option<&Path>,
        opts: &SyncImportOptions,
    ) -> Result<ImportPlan> {
        let Some(state) = self.read_sync_state()? else {
            return Err(MnemoError::Invalid(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };
        let now_ms = opts.now_ms.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64)
        });
        let now_secs = (now_ms / 1000) as i64;
        let prefix = group_prefix(&state.group_id);
        let self_hex = id_hex(&state.replica_id);
        let sync_key = crypto::derive_sync_key(&state.group_id, &state.group_key, state.key_epoch);
        let local_embedder = self.embedder_identity()?;
        let local_dims = self.dimensions;
        let local_float_vectors = self.float_vectors();

        // Determine single-file vs directory scan.
        let (source, scan, enforce_filename_match) =
            resolve_import_source(path_or_dir, &state, &prefix, opts.allow_git_repo)?;

        let mut skipped_applied = 0usize;
        let mut skipped_self = 0usize;
        let mut gaps: Vec<SequenceGap> = Vec::new();
        let mut peer_batches: BTreeMap<String, Vec<OpenedEnvelope>> = BTreeMap::new();

        for (rep_hex, files) in &scan.by_replica {
            if *rep_hex == self_hex {
                // Self-replica verification (RB-021.5): refuse seq > local_seq
                // or self_tags GCM mismatch; skip cleanly when matching.
                for env in files {
                    let bytes = read_envelope_bounded(File::open(&env.path)?)?;
                    let (header, tag) = peek_envelope_header(&bytes)?;
                    if header.group_id != state.group_id {
                        return Err(MnemoError::Invalid(format!(
                            "sync import refused: self-named envelope {} belongs to a different \
                             sync group ({})",
                            env.path.display(),
                            id_hex(&header.group_id)
                        )));
                    }
                    if enforce_filename_match
                        && (id_hex(&header.replica_id) != *rep_hex || header.seq != env.seq)
                    {
                        return Err(MnemoError::Invalid(format!(
                            "sync import refused: envelope {} filename ({}-{}) does not match \
                             authenticated header ({}-{})",
                            env.path.display(),
                            rep_hex,
                            env.seq,
                            id_hex(&header.replica_id),
                            header.seq
                        )));
                    }
                    if header.seq > state.local_seq {
                        return Err(MnemoError::Invalid(format!(
                            "sync import refused: found self-replica envelope seq {} > local_seq {} \
                             for replica {} (split-brain: another copy is exporting under the same \
                             replica ID; run `mnemo sync new-replica` on the copied brain)",
                            header.seq, state.local_seq, self_hex
                        )));
                    }
                    match state.self_tags.get(&header.seq) {
                        Some(expected) if *expected == tag => {
                            skipped_self += 1;
                        }
                        _ => {
                            return Err(MnemoError::Invalid(format!(
                                "sync import refused: self-replica envelope {} (seq {}) failed \
                                 self-tag verification (GCM tag mismatch; another copy wrote a \
                                 different envelope under replica ID {} or the file was tampered)",
                                env.path.display(),
                                header.seq,
                                self_hex
                            )));
                        }
                    }
                }
                continue;
            }

            // Peer replica stream: walk contiguous seq starting from version_vector[peer] + 1.
            let mut expected_seq = state.version_vector.get(rep_hex).copied().unwrap_or(0) + 1;
            let mut ready: Vec<OpenedEnvelope> = Vec::new();
            for env in files {
                if env.seq < expected_seq {
                    skipped_applied += 1;
                    continue;
                }
                if env.seq > expected_seq {
                    let matching_pending = scan
                        .pending_files
                        .iter()
                        .find(|p| {
                            p.replica_id.as_deref() == Some(rep_hex.as_str())
                                && p.seq == Some(expected_seq)
                        })
                        .cloned();
                    gaps.push(SequenceGap {
                        replica_id: rep_hex.clone(),
                        peer_label: state.peer_labels.get(rep_hex).and_then(|m| m.label.clone()),
                        expected_seq,
                        found_seq: env.seq,
                        matching_pending,
                    });
                    // Stop this peer's stream; other peers continue.
                    break;
                }

                let bytes = read_envelope_bounded(File::open(&env.path)?)?;
                let opened =
                    open_envelope_bytes(&bytes, &state.group_id, state.key_epoch, &sync_key)?;
                if enforce_filename_match
                    && (id_hex(&opened.header.replica_id) != *rep_hex
                        || opened.header.seq != env.seq)
                {
                    return Err(MnemoError::Invalid(format!(
                        "sync import refused: envelope {} filename ({}-{}) does not match \
                         authenticated header ({}-{})",
                        env.path.display(),
                        rep_hex,
                        env.seq,
                        id_hex(&opened.header.replica_id),
                        opened.header.seq
                    )));
                }
                validate_envelope_compat(
                    &opened,
                    &env.path,
                    local_dims,
                    local_float_vectors,
                    &local_embedder,
                )?;
                ready.push(opened);
                expected_seq += 1;
            }

            if !ready.is_empty() {
                peer_batches.insert(rep_hex.clone(), ready);
            }
        }

        // Collect all incoming memories across ready peer batches to load the
        // exact bounded-RSS local slice once.
        let mut all_incoming: Vec<&Memory> = Vec::new();
        let mut envelopes_applied = 0usize;
        let mut max_imported_hlc = 0u64;
        for batch in peer_batches.values() {
            envelopes_applied += batch.len();
            for env in batch {
                for m in &env.memories {
                    if let Some(h) = m.metadata.get(MNEMO_META_HLC).and_then(Value::as_u64) {
                        max_imported_hlc = max_imported_hlc.max(h);
                    }
                    all_incoming.push(m);
                }
            }
        }

        let mut next_state = state.clone();
        let mut bound_on_import = false;
        if next_state.bound_origin_hash.is_none() {
            next_state.bound_origin_hash = Some(compute_origin_hash(
                &next_state.group_id,
                &next_state.replica_id,
                &self.path,
            )?);
            bound_on_import = true;
        }

        let mut notices = Vec::new();
        if max_imported_hlc > 0 {
            let now = self.hlc_now_ms();
            if max_imported_hlc > now.saturating_add(HLC_AHEAD_NOTICE_MS) {
                notices.push(clock_ahead_notice(max_imported_hlc - now));
            }
        }

        if peer_batches.is_empty() {
            return Ok(ImportPlan {
                source,
                envelopes_applied: 0,
                skipped_applied,
                skipped_self,
                local_slice: HashMap::new(),
                merged_records: BTreeMap::new(),
                records_added: 0,
                records_updated: 0,
                records_removed: 0,
                conflicts_detected: 0,
                kept_keys: Vec::new(),
                gaps,
                pending_files: scan.pending_files,
                conflict_copies: scan.conflict_copies,
                notices,
                max_imported_hlc: 0,
                next_state,
                bound_on_import,
            });
        }

        // Load exact bounded-RSS local slice (RB-021.4 item 3).
        let (local_slice, local_deleted) = self.load_local_slice(&all_incoming)?;
        let local_vec: Vec<Memory> = local_slice.values().cloned().collect();
        let hasher = ProdHasher { dims: local_dims };

        let mut working = state_from_memories(&local_vec, &local_deleted);

        // Merge each peer's contiguous ready batch via shared sync::core (RB-021.4 item 4).
        // Use balanced pairwise reduction (valid by Kani-proved Law 2 associativity)
        // so multi-chunk full catch-up batches (e.g. 14 chunks for 100K records)
        // run in O(K log K) instead of O(K^2).
        for (rep_hex, batch) in &peer_batches {
            let mut states: Vec<_> = batch
                .iter()
                .map(|env| state_from_memories(&env.memories, &[]))
                .collect();
            while states.len() > 1 {
                let mut next_level = Vec::with_capacity(states.len().div_ceil(2));
                let mut it = states.into_iter();
                while let Some(left) = it.next() {
                    if let Some(right) = it.next() {
                        next_level.push(merge_states(&left, &right, now_ms, &hasher));
                    } else {
                        next_level.push(left);
                    }
                }
                states = next_level;
            }
            let peer_state = states.into_iter().next().expect("non-empty batch");
            working = merge_states(&working, &peer_state, now_ms, &hasher);

            let last_env = batch.last().expect("non-empty batch");
            next_state
                .version_vector
                .insert(rep_hex.clone(), last_env.header.seq);
            let latest_label = batch
                .iter()
                .rev()
                .find_map(|e| e.payload.device_label.clone());
            next_state
                .peer_labels
                .entry(rep_hex.clone())
                .and_modify(|pm| {
                    if latest_label.is_some() {
                        pm.label = latest_label.clone();
                    }
                    pm.last_imported_at = Some(now_secs);
                })
                .or_insert(PeerMeta {
                    label: latest_label,
                    last_imported_at: Some(now_secs),
                });
        }

        let merged_list = memories_from_state(&working);
        let merged_records: BTreeMap<u128, Memory> =
            merged_list.into_iter().map(|m| (m.id.0, m)).collect();

        // Compute diff counts, newly flagged conflicts, and scoped kept_keys.
        let mut records_added = 0usize;
        let mut records_updated = 0usize;
        let mut records_removed = 0usize;
        let mut conflicts_detected = 0usize;

        // Check whether any local record (or unmaterialized markerless local
        // delete, RB-022.3) in the touched slice has unexported local changes
        // (e.g. caller ran `sync_import` BEFORE `sync_export`). Records
        // arriving verbatim from `all_incoming` are always tracked in
        // `imported` (zero ping-pong), whereas newly synthesized merge products
        // (merged winners, conflict copies, relinked keys, synthesized
        // `older_delete_id` tombstones) are tracked in `imported` only when
        // every local slice record/delete was already synced (so peers already
        // hold both inputs); otherwise they stay unsynced so the next
        // `sync_export` delivers this replica's local changes to peers.
        let tombstoned_in_slice: HashSet<u128> = local_slice
            .values()
            .filter(|m| is_tombstone(m))
            .filter_map(|m| ulid_at(m, MNEMO_META_TOMBSTONE_OF))
            .collect();
        let has_unmaterialized_local_delete = local_deleted
            .iter()
            .any(|d| !tombstoned_in_slice.contains(&d.0));
        let has_unsynced_local = has_unmaterialized_local_delete
            || local_slice.values().any(|old| {
                if !super::sync_ops::is_syncable_memory(old) {
                    return false;
                }
                let id_str = old.id.to_string();
                let v = sync_record_ver(old);
                state.exported.get(&id_str) != Some(&v) && state.imported.get(&id_str) != Some(&v)
            });

        for &id in local_slice.keys() {
            if !merged_records.contains_key(&id) {
                records_removed += 1;
                let id_str = Ulid(id).to_string();
                next_state.exported.remove(&id_str);
                next_state.imported.remove(&id_str);
            }
        }
        let mut incoming_by_id: HashMap<u128, Vec<&Memory>> =
            HashMap::with_capacity(all_incoming.len());
        for &inc in &all_incoming {
            incoming_by_id.entry(inc.id.0).or_default().push(inc);
        }

        for (id, m) in &merged_records {
            let id_str = m.id.to_string();
            let ver = sync_record_ver(m);
            let verbatim_from_incoming = incoming_by_id
                .get(id)
                .is_some_and(|list| list.iter().any(|inc| same_memory_for_import(inc, m)));
            let mark_as_imported = verbatim_from_incoming || !has_unsynced_local;
            match local_slice.get(id) {
                None => {
                    records_added += 1;
                    if is_merge_conflict(m) {
                        conflicts_detected += 1;
                    }
                    if mark_as_imported {
                        next_state.imported.insert(id_str, ver);
                    } else {
                        next_state.exported.remove(&id_str);
                        next_state.imported.remove(&id_str);
                    }
                }
                Some(old) => {
                    if !same_memory_for_import(old, m) {
                        records_updated += 1;
                        if is_merge_conflict(m) && !is_merge_conflict(old) {
                            conflicts_detected += 1;
                        }
                        next_state.exported.remove(&id_str);
                        if mark_as_imported {
                            next_state.imported.insert(id_str, ver);
                        } else {
                            next_state.imported.remove(&id_str);
                        }
                    } else if verbatim_from_incoming {
                        // Incoming carried an identical copy of a local record;
                        // ensure it's tracked so it won't re-export unnecessarily.
                        if !next_state.exported.contains_key(&id_str) {
                            next_state.imported.insert(id_str, ver);
                        }
                    }
                }
            }
        }

        let kept_keys =
            compute_scoped_kept_keys(&local_slice, &all_incoming, &merged_records, &state);

        Ok(ImportPlan {
            source,
            envelopes_applied,
            skipped_applied,
            skipped_self,
            local_slice,
            merged_records,
            records_added,
            records_updated,
            records_removed,
            conflicts_detected,
            kept_keys,
            gaps,
            pending_files: scan.pending_files,
            conflict_copies: scan.conflict_copies,
            notices,
            max_imported_hlc,
            next_state,
            bound_on_import,
        })
    }

    /// Load the exact bounded-RSS local slice that can interact with `incoming`
    /// during `merge_states` (`RB-021.4` item 3):
    /// - direct ID matches, tombstone targets, merge sources, `older_delete_id`s;
    /// - `(e.id >> 80)` conflict copies of touched facts;
    /// - all local versions of touched key slots (`RowV9.key_hash`);
    /// - all local turns of touched threads (`RowV9.thread_hash`);
    /// - all local tasks/findings only when any task/finding is touched;
    /// - all local manifests only when any manifest is touched;
    /// - all local tombstones matching any touched ID, slot, or thread;
    /// - 2-pass closure so legacy markerless tombstones (missing `_mnemo.tombstone_key`
    ///   or `_mnemo.tombstone_thread`) still pull in sibling versions/turns/tasks.
    fn load_local_slice(
        &mut self,
        incoming: &[&Memory],
    ) -> Result<(HashMap<u128, Memory>, Vec<Ulid>)> {
        let mut touched_ids: HashSet<u128> = HashSet::new();
        let mut touched_ts48: HashSet<u64> = HashSet::new();
        let mut touched_key_hashes: HashSet<u32> = HashSet::new();
        let mut touched_thread_hashes: HashSet<u32> = HashSet::new();
        let mut touched_tasks_or_findings = false;
        let mut touched_manifest = false;

        let add_id = |id: u128, ids: &mut HashSet<u128>, ts: &mut HashSet<u64>| {
            ids.insert(id);
            ts.insert((id >> 80) as u64);
        };

        for m in incoming {
            add_id(m.id.0, &mut touched_ids, &mut touched_ts48);
            touched_ids.insert(older_delete_id(m.id.0));
            if let Some(t) = ulid_at(m, MNEMO_META_TOMBSTONE_OF) {
                add_id(t, &mut touched_ids, &mut touched_ts48);
            }
            if let Some(src) = ulid_at(m, MNEMO_META_MERGE_SOURCE) {
                add_id(src, &mut touched_ids, &mut touched_ts48);
            }
            if let Some(kh) = key_hash_of_memory(m) {
                touched_key_hashes.insert(kh);
            }
            if let Some(th) = thread_hash_of_memory(m) {
                touched_thread_hashes.insert(th);
            }
            if is_task_or_finding(m) {
                touched_tasks_or_findings = true;
            }
            if is_manifest_memory(m) {
                touched_manifest = true;
            }
        }

        // Snapshot catalog rows to avoid borrow conflicts while reading.
        let mut live_ids: HashSet<u128> = HashSet::new();
        let mut live_rows: Vec<CatalogEntry> = Vec::new();
        let mut deleted_rows: Vec<u128> = Vec::new();
        let mut tombstone_rows: Vec<CatalogEntry> = Vec::new();
        for e in &self.catalog {
            if !e.deleted {
                live_ids.insert(e.id);
                let is_tomb_row = e.v9.is_none_or(|r| {
                    r.kind == ROW_KIND_COORDINATION
                        && r.memory_type == memory_type_code(MemoryType::Working)
                });
                if is_tomb_row {
                    tombstone_rows.push(e.clone());
                }
                live_rows.push(e.clone());
            }
        }
        for e in &self.catalog {
            if e.deleted && !live_ids.contains(&e.id) {
                deleted_rows.push(e.id);
            }
        }

        let mut loaded: HashMap<u128, Memory> = HashMap::new();

        // Pass 1: load candidate live rows matching seeds.
        for e in &live_rows {
            if loaded.contains_key(&e.id) {
                continue;
            }
            if row_matches_slice(
                e,
                &touched_ids,
                &touched_ts48,
                &touched_key_hashes,
                &touched_thread_hashes,
                touched_tasks_or_findings,
                touched_manifest,
            ) {
                let m = self.read_memory(e)?;
                loaded.insert(e.id, m);
            }
        }

        // Pass 2 closure: expand seeds from Pass 1 loaded records (handles
        // older-build markerless tombstones lacking `_mnemo.tombstone_key` /
        // `_mnemo.tombstone_thread` whose target record was loaded in Pass 1).
        let mut grew = false;
        let pass1_vals: Vec<Memory> = loaded.values().cloned().collect();
        for m in &pass1_vals {
            if let Some(kh) = key_hash_of_memory(m) {
                if touched_key_hashes.insert(kh) {
                    grew = true;
                }
            }
            if let Some(th) = thread_hash_of_memory(m) {
                if touched_thread_hashes.insert(th) {
                    grew = true;
                }
            }
            if is_task_or_finding(m) && !touched_tasks_or_findings {
                touched_tasks_or_findings = true;
                grew = true;
            }
            if is_manifest_memory(m) && !touched_manifest {
                touched_manifest = true;
                grew = true;
            }
            if let Some(src) = ulid_at(m, MNEMO_META_MERGE_SOURCE) {
                if touched_ids.insert(src) {
                    touched_ts48.insert((src >> 80) as u64);
                    grew = true;
                }
            }
        }

        if grew {
            for e in &live_rows {
                if loaded.contains_key(&e.id) {
                    continue;
                }
                if row_matches_slice(
                    e,
                    &touched_ids,
                    &touched_ts48,
                    &touched_key_hashes,
                    &touched_thread_hashes,
                    touched_tasks_or_findings,
                    touched_manifest,
                ) {
                    let m = self.read_memory(e)?;
                    loaded.insert(e.id, m);
                }
            }
        }

        // Collect all loaded record IDs into touched_ids/ts48 before checking
        // local tombstones so a local tombstone targeting any sibling version
        // in a touched key slot or thread is always included (prevents resurrection!).
        for &id in loaded.keys() {
            touched_ids.insert(id);
            touched_ts48.insert((id >> 80) as u64);
        }

        // Load relevant local tombstones (tiny bucket: ROW_KIND_COORDINATION + Working).
        for e in &tombstone_rows {
            if loaded.contains_key(&e.id) {
                continue;
            }
            let m = self.read_memory(e)?;
            if !is_tombstone(&m) {
                continue;
            }
            let target_matches = ulid_at(&m, MNEMO_META_TOMBSTONE_OF).is_some_and(|t| {
                touched_ids.contains(&t) || touched_ts48.contains(&((t >> 80) as u64))
            });
            let key_matches =
                key_hash_of_memory(&m).is_some_and(|kh| touched_key_hashes.contains(&kh));
            let thread_matches =
                thread_hash_of_memory(&m).is_some_and(|th| touched_thread_hashes.contains(&th));
            if target_matches || key_matches || thread_matches {
                loaded.insert(e.id, m);
            }
        }

        // Include relevant local markerless deleted catalog rows so `merge_states`
        // honors them identically on both `sync_import` and `sync_import_dry_run`.
        let local_deleted: Vec<Ulid> = deleted_rows
            .into_iter()
            .filter(|d| touched_ids.contains(d) || touched_ts48.contains(&((*d >> 80) as u64)))
            .map(Ulid)
            .collect();

        Ok((loaded, local_deleted))
    }
}

fn resolve_group_dir(sync_root: &Path, group_prefix: &str) -> PathBuf {
    let sub = sync_root.join(group_prefix);
    if sub.exists() {
        return sub;
    }
    if sync_root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == group_prefix)
    {
        return sync_root.to_path_buf();
    }
    sub
}

fn resolve_import_source(
    path_or_dir: Option<&Path>,
    state: &SyncState,
    prefix: &str,
    allow_git_repo: bool,
) -> Result<(PathBuf, FolderScan, bool)> {
    if let Some(p) = path_or_dir {
        if p.is_file() {
            let norm = super::backup::normalised(p)?;
            if path_contains_dot_git(&norm) {
                return Err(MnemoError::Invalid(format!(
                    "sync import refused: {} is inside a .git directory",
                    norm.display()
                )));
            }
            if let Some(parent) = norm.parent() {
                if !parent.as_os_str().is_empty() {
                    validate_sync_dir(parent, allow_git_repo)?;
                }
            }
            let file_name = norm.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let (rep_hex, seq, enforce_name) = match parse_envelope_filename(file_name) {
                Some((r, s)) => (r, s, true),
                None => {
                    let bytes = read_envelope_bounded(File::open(&norm)?)?;
                    let (hdr, _) = peek_envelope_header(&bytes)?;
                    (id_hex(&hdr.replica_id), hdr.seq, false)
                }
            };
            let mut scan = FolderScan::default();
            scan.by_replica.insert(
                rep_hex.clone(),
                vec![ScannedEnvelope {
                    path: norm.clone(),
                    replica_id: rep_hex,
                    seq,
                }],
            );
            return Ok((norm, scan, enforce_name));
        }
    }

    let raw_dir: PathBuf = match path_or_dir {
        Some(d) => d.to_path_buf(),
        None => match &state.default_dir {
            Some(d) => PathBuf::from(d),
            None => {
                return Err(MnemoError::Invalid(
                    "no sync directory or envelope path given and no default_dir configured; \
                     pass a path or run `mnemo sync set-dir <DIR>`"
                        .into(),
                ));
            }
        },
    };
    let sync_dir = validate_sync_dir(&raw_dir, allow_git_repo)?;
    let group_dir = resolve_group_dir(&sync_dir, prefix);
    let scan = scan_group_dir(&group_dir)?;
    Ok((sync_dir, scan, true))
}

fn validate_envelope_compat(
    opened: &OpenedEnvelope,
    path: &Path,
    local_dims: usize,
    local_float_vectors: bool,
    local_embedder: &Option<crate::embed::EmbedderIdentity>,
) -> Result<()> {
    if opened.payload.dimensions as usize != local_dims {
        return Err(MnemoError::DimensionMismatch {
            expected: local_dims,
            got: opened.payload.dimensions as usize,
        });
    }
    if opened.payload.float_vectors != local_float_vectors {
        return Err(MnemoError::Invalid(format!(
            "sync import refused ({}): float_vectors mismatch (envelope has {}, this brain has {})",
            path.display(),
            opened.payload.float_vectors,
            local_float_vectors
        )));
    }
    let env_embedder = opened
        .payload
        .embedder
        .as_ref()
        .map(EnvelopeEmbedder::to_identity);
    if *local_embedder != env_embedder {
        let fmt_emb = |e: &Option<crate::embed::EmbedderIdentity>| {
            e.as_ref().map_or("none".to_string(), |i| i.describe())
        };
        return Err(MnemoError::Invalid(format!(
            "sync import refused ({}): embedder mismatch (local {}, envelope {})",
            path.display(),
            fmt_emb(local_embedder),
            fmt_emb(&env_embedder)
        )));
    }
    Ok(())
}

fn row_matches_slice(
    e: &CatalogEntry,
    touched_ids: &HashSet<u128>,
    touched_ts48: &HashSet<u64>,
    touched_key_hashes: &HashSet<u32>,
    touched_thread_hashes: &HashSet<u32>,
    touched_tasks_or_findings: bool,
    touched_manifest: bool,
) -> bool {
    if touched_ids.contains(&e.id) || touched_ts48.contains(&((e.id >> 80) as u64)) {
        return true;
    }
    let Some(r) = e.v9 else {
        return true;
    };
    if r.key_hash != 0 && touched_key_hashes.contains(&r.key_hash) {
        return true;
    }
    if r.kind == ROW_KIND_TURN && touched_thread_hashes.contains(&r.thread_hash) {
        return true;
    }
    if touched_tasks_or_findings
        && r.kind == ROW_KIND_COORDINATION
        && r.memory_type != memory_type_code(MemoryType::Working)
    {
        return true;
    }
    if touched_manifest && r.kind == ROW_KIND_ONBOARDING {
        return true;
    }
    false
}

fn ulid_at(m: &Memory, key: &str) -> Option<u128> {
    meta_str(m, key)
        .and_then(|s| Ulid::from_string(s).ok())
        .map(|u| u.0)
}

fn key_hash_of_memory(m: &Memory) -> Option<u32> {
    if let Some(k) = meta_str(m, MNEMO_META_KEY) {
        let slot = Mnemo::key_slot_for(m, k);
        return Some(fnv1a32(&[
            slot.scope_owner.as_deref().unwrap_or("").as_bytes(),
            slot.key.as_bytes(),
        ]));
    }
    if is_tombstone(m) {
        if let Some(tk) = meta_str(m, MNEMO_META_TOMBSTONE_KEY) {
            let owner = meta_str(m, MNEMO_META_TOMBSTONE_OWNER).unwrap_or("");
            return Some(fnv1a32(&[owner.as_bytes(), tk.as_bytes()]));
        }
    }
    None
}

fn thread_hash_of_memory(m: &Memory) -> Option<u32> {
    if let Some(t) = meta_str(m, MNEMO_META_THREAD) {
        return Some(fnv1a32(&[t.as_bytes()]));
    }
    if is_tombstone(m) {
        if let Some(t) = meta_str(m, MNEMO_META_TOMBSTONE_THREAD) {
            return Some(fnv1a32(&[t.as_bytes()]));
        }
    }
    None
}

fn is_task_or_finding(m: &Memory) -> bool {
    matches!(
        meta_str(m, MNEMO_META_KIND),
        Some(MNEMO_META_KIND_TASK | MNEMO_META_KIND_FINDING)
    )
}

fn is_manifest_memory(m: &Memory) -> bool {
    !m.metadata.contains_key(MNEMO_META_KIND)
        && m.metadata
            .get("topic")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("manifest"))
}

fn same_memory_for_import(a: &Memory, b: &Memory) -> bool {
    a.id == b.id
        && a.content == b.content
        && a.memory_type == b.memory_type
        && a.scope == b.scope
        && a.agent_id == b.agent_id
        && a.session_id == b.session_id
        && a.importance.to_bits() == b.importance.to_bits()
        && a.created_at == b.created_at
        && a.ttl_secs == b.ttl_secs
        && a.metadata == b.metadata
        && a.vector.len() == b.vector.len()
        && a.vector
            .iter()
            .zip(&b.vector)
            .all(|(x, y)| x.to_bits() == y.to_bits())
}

/// Scoped `kept_keys` for incremental change sets (`RB-021.4` item 3):
/// only report a key where a delete on one side met a genuinely unseen live
/// version on the other side, avoiding false positives when a peer deletes an
/// old superseded version while keeping a newer version already present on both
/// sides.
fn compute_scoped_kept_keys(
    local_slice: &HashMap<u128, Memory>,
    incoming: &[&Memory],
    merged: &BTreeMap<u128, Memory>,
    prior_state: &SyncState,
) -> Vec<SyncKeptKey> {
    let incoming_ids: HashSet<u128> = incoming.iter().map(|m| m.id.0).collect();
    let mut out = Vec::new();
    let mut seen: BTreeSet<(Option<String>, String, u128, u128)> = BTreeSet::new();

    // Find surviving live keyed records in `merged`.
    let mut live_by_slot: BTreeMap<(Option<String>, String), Vec<u128>> = BTreeMap::new();
    for (id, m) in merged {
        if let Some(k) = meta_str(m, MNEMO_META_KEY) {
            if !m.metadata.contains_key(MNEMO_META_SUPERSEDED_BY) {
                let slot = Mnemo::key_slot_for(m, k);
                live_by_slot
                    .entry((slot.scope_owner, slot.key))
                    .or_default()
                    .push(*id);
            }
        }
    }

    // Case 1: local had a keyed tombstone, and incoming brought a brand-new
    // live version of the same slot that local did not previously hold.
    for m in local_slice.values() {
        if !is_tombstone(m) {
            continue;
        }
        let Some(tk) = meta_str(m, MNEMO_META_TOMBSTONE_KEY) else {
            continue;
        };
        let Some(target) = ulid_at(m, MNEMO_META_TOMBSTONE_OF) else {
            continue;
        };
        let owner = meta_str(m, MNEMO_META_TOMBSTONE_OWNER).map(str::to_string);
        if let Some(live_ids) = live_by_slot.get(&(owner.clone(), tk.to_string())) {
            for &live_id in live_ids {
                if !local_slice.contains_key(&live_id) && incoming_ids.contains(&live_id) {
                    let key_tuple = (owner.clone(), tk.to_string(), live_id, target);
                    if seen.insert(key_tuple) {
                        out.push(SyncKeptKey {
                            owner: owner.clone(),
                            key: tk.to_string(),
                            kept_id: Ulid(live_id).to_string(),
                            deleted_id: Ulid(target).to_string(),
                        });
                    }
                }
            }
        }
    }

    // Case 2: incoming brought a keyed tombstone, and local had a concurrent
    // live version of the same slot that was NOT in incoming and NOT already
    // exported/imported (so the peer had never seen it).
    for m in incoming {
        if !is_tombstone(m) {
            continue;
        }
        let Some(tk) = meta_str(m, MNEMO_META_TOMBSTONE_KEY) else {
            continue;
        };
        let Some(target) = ulid_at(m, MNEMO_META_TOMBSTONE_OF) else {
            continue;
        };
        let owner = meta_str(m, MNEMO_META_TOMBSTONE_OWNER).map(str::to_string);
        if let Some(live_ids) = live_by_slot.get(&(owner.clone(), tk.to_string())) {
            for &live_id in live_ids {
                let id_str = Ulid(live_id).to_string();
                let peer_never_saw = local_slice.contains_key(&live_id)
                    && !incoming_ids.contains(&live_id)
                    && !prior_state.exported.contains_key(&id_str)
                    && !prior_state.imported.contains_key(&id_str);
                if peer_never_saw {
                    let key_tuple = (owner.clone(), tk.to_string(), live_id, target);
                    if seen.insert(key_tuple) {
                        out.push(SyncKeptKey {
                            owner: owner.clone(),
                            key: tk.to_string(),
                            kept_id: id_str,
                            deleted_id: Ulid(target).to_string(),
                        });
                    }
                }
            }
        }
    }

    out
}

// === SharedMnemo wrappers =================================================

impl SharedMnemo {
    /// Incrementally import ready `MNSYNC1` envelopes in place
    /// ([`Mnemo::sync_import`]), inside a write window.
    pub fn sync_import(
        &mut self,
        path_or_dir: Option<&Path>,
        opts: &SyncImportOptions,
    ) -> Result<SyncImportReport> {
        let p = path_or_dir.map(Path::to_path_buf);
        self.write(|db| db.sync_import(p.as_deref(), opts))
    }

    /// Strictly read-only import dry-run ([`Mnemo::sync_import_dry_run`]),
    /// inside a read window (takes only a shared lock; never burns `wal_seq`).
    pub fn sync_import_dry_run(
        &mut self,
        path_or_dir: Option<&Path>,
        opts: &SyncImportOptions,
    ) -> Result<SyncImportReport> {
        let p = path_or_dir.map(Path::to_path_buf);
        self.read(|db| db.sync_import_dry_run(p.as_deref(), opts))
    }

    /// Run a full two-way folder sync (export then import,
    /// [`Mnemo::sync_folder`]), inside a write window.
    pub fn sync_folder(
        &mut self,
        dir: Option<&Path>,
        opts: &SyncFolderOptions,
    ) -> Result<SyncFolderReport> {
        let d = dir.map(Path::to_path_buf);
        self.write(|db| db.sync_folder(d.as_deref(), opts))
    }

    /// Strictly read-only sync status ([`Mnemo::sync_status`]), inside a read
    /// window. Never exposes `group_key`.
    pub fn sync_status(
        &mut self,
        dir: Option<&Path>,
        allow_git_repo: bool,
    ) -> Result<Option<SyncStatusReport>> {
        let d = dir.map(Path::to_path_buf);
        self.read(|db| db.sync_status(d.as_deref(), allow_git_repo))
    }
}
