//! Snapshots and point-in-time recovery (restore, retention), and sessions.

use super::*;

impl Mnemo {
    /// Begin a conversation [`Session`](crate::Session) for `agent_id`.
    ///
    /// The session borrows the database for its lifetime, records turns as
    /// working memory, and consolidates them into episodic memory when closed.
    pub fn session(&mut self, agent_id: impl Into<String>) -> crate::session::Session<'_> {
        crate::session::Session::new(self, agent_id.into())
    }

    // --- snapshots & point-in-time recovery ------------------------------

    /// Every committed transaction, oldest first — the restore points
    /// available to [`Mnemo::restore_to`] and [`Mnemo::restore_to_time`].
    ///
    /// Each `flush` appends one snapshot. Because the storage engine is
    /// append-only, the pages a past flush wrote are still on disk, so any
    /// listed snapshot can be reinstated exactly. The history reaches back to
    /// the last [`Mnemo::compact_file`], which reclaims space by collapsing
    /// it.
    pub fn snapshots(&self) -> Vec<SnapshotInfo> {
        let mut v: Vec<SnapshotInfo> = self
            .manifest
            .iter()
            .map(|s| SnapshotInfo {
                txn_id: s.txn_id,
                created_at: s.created_at,
                memory_count: s.memory_count,
            })
            .collect();
        v.sort_by_key(|s| s.txn_id);
        v
    }

    /// v0.24.0 (`REV-018.2`, `REV-027.3`): strictly read-only, privacy-safe
    /// diff between two retained snapshots (`txn_a` -> `txn_b`).
    ///
    /// Reports added, modified, superseded, deleted, and `private_omitted`
    /// counts plus per-record summary rows (ULID, kind, key/slug, one-line
    /// snippet). When `include_private` is `false` (the default), any record
    /// whose visibility is `private` in either snapshot is strictly omitted
    /// from `entries` and counted only in `private_omitted`.
    pub fn snapshot_diff(
        &mut self,
        txn_a: u64,
        txn_b: u64,
        include_private: bool,
    ) -> Result<SnapshotDiff> {
        use std::collections::{BTreeMap, BTreeSet};

        let snap_a = self
            .manifest
            .iter()
            .find(|s| s.txn_id == txn_a)
            .cloned()
            .ok_or_else(|| MnemoError::NotFound(format!("snapshot txn {txn_a}")))?;
        let snap_b = self
            .manifest
            .iter()
            .find(|s| s.txn_id == txn_b)
            .cloned()
            .ok_or_else(|| MnemoError::NotFound(format!("snapshot txn {txn_b}")))?;

        let cat_a = {
            let base = load_catalog(
                &mut self.pager,
                snap_a.catalog_start,
                snap_a.catalog_pages,
                snap_a.catalog_len,
                snap_a.catalog_gen(),
            )?;
            apply_delta_chain(&mut self.pager, base, snap_a.delta_head())?.0
        };
        let cat_b = {
            let base = load_catalog(
                &mut self.pager,
                snap_b.catalog_start,
                snap_b.catalog_pages,
                snap_b.catalog_len,
                snap_b.catalog_gen(),
            )?;
            apply_delta_chain(&mut self.pager, base, snap_b.delta_head())?.0
        };

        let map_a: BTreeMap<u128, CatalogEntry> = cat_a
            .into_iter()
            .filter(|e| !e.deleted)
            .map(|e| (e.id, e))
            .collect();
        let map_b: BTreeMap<u128, CatalogEntry> = cat_b
            .into_iter()
            .filter(|e| !e.deleted)
            .map(|e| (e.id, e))
            .collect();

        let mut all_ids: BTreeSet<u128> = BTreeSet::new();
        all_ids.extend(map_a.keys().copied());
        all_ids.extend(map_b.keys().copied());

        let mut added = 0usize;
        let mut modified = 0usize;
        let mut superseded = 0usize;
        let mut deleted = 0usize;
        let mut private_omitted = 0usize;
        let mut entries = Vec::new();

        for id in all_ids {
            match (map_a.get(&id), map_b.get(&id)) {
                (None, Some(eb)) => {
                    let m = self.read_memory_meta(eb)?;
                    if is_tombstone(&m) {
                        continue;
                    }
                    let vis = crate::memory::visibility_of(&m);
                    if vis == "private" && !include_private {
                        private_omitted += 1;
                        continue;
                    }
                    added += 1;
                    entries.push(snapshot_diff_entry(&m, SnapshotDiffKind::Added));
                }
                (Some(ea), None) => {
                    let m = self.read_memory_meta(ea)?;
                    if is_tombstone(&m) {
                        continue;
                    }
                    let vis = crate::memory::visibility_of(&m);
                    if vis == "private" && !include_private {
                        private_omitted += 1;
                        continue;
                    }
                    deleted += 1;
                    entries.push(snapshot_diff_entry(&m, SnapshotDiffKind::Deleted));
                }
                (Some(ea), Some(eb)) => {
                    let same_storage = ea.start_page == eb.start_page
                        && ea.page_count == eb.page_count
                        && ea.len == eb.len
                        && ea.gen == eb.gen
                        && ea.v9.map(|r| (r.rec_slot, r.flags))
                            == eb.v9.map(|r| (r.rec_slot, r.flags));
                    if same_storage {
                        continue;
                    }
                    let ma = self.read_memory_meta(ea)?;
                    let mb = self.read_memory_meta(eb)?;
                    if is_tombstone(&ma) && is_tombstone(&mb) {
                        continue;
                    }
                    let was_superseded = ma.metadata.contains_key(MNEMO_META_SUPERSEDED_BY);
                    let now_superseded = mb.metadata.contains_key(MNEMO_META_SUPERSEDED_BY);
                    let change = if !was_superseded && now_superseded {
                        SnapshotDiffKind::Superseded
                    } else if ma.content != mb.content
                        || ma.metadata != mb.metadata
                        || ma.importance != mb.importance
                        || ma.ttl_secs != mb.ttl_secs
                        || ma.memory_type != mb.memory_type
                    {
                        SnapshotDiffKind::Modified
                    } else {
                        continue;
                    };
                    let vis_a = crate::memory::visibility_of(&ma);
                    let vis_b = crate::memory::visibility_of(&mb);
                    if (vis_a == "private" || vis_b == "private") && !include_private {
                        private_omitted += 1;
                        continue;
                    }
                    match change {
                        SnapshotDiffKind::Superseded => superseded += 1,
                        SnapshotDiffKind::Modified => modified += 1,
                        _ => {}
                    }
                    entries.push(snapshot_diff_entry(&mb, change));
                }
                (None, None) => {}
            }
        }

        Ok(SnapshotDiff {
            txn_a,
            txn_b,
            added,
            modified,
            superseded,
            deleted,
            private_omitted,
            include_private,
            entries,
        })
    }

    /// INSP-1 step 4 (RB-001.25): what is restorable right now, from the
    /// retained snapshots rather than the retention policy: how many there
    /// are, when the oldest was committed, and the bytes they keep from
    /// reuse (free pages freed after the oldest one; v9's pin). Reads only
    /// the manifest and the free list, so it's as cheap as `snapshots()`.
    pub(super) fn restore_points(&self) -> RestorePoints {
        let oldest = self.manifest.iter().min_by_key(|s| s.txn_id);
        RestorePoints {
            retained: self.manifest.len(),
            oldest_at: oldest.map(|s| s.created_at),
            pinned_bytes: match oldest {
                Some(o) if self.is_v9() => self.free.pinned_pages(o.txn_id) * PAGE_SIZE as u64,
                _ => 0,
            },
        }
    }

    /// Load a past snapshot's state and commit it as a new transaction.
    pub(super) fn apply_snapshot(&mut self, snap: &Snapshot) -> Result<()> {
        let catalog = load_catalog(
            &mut self.pager,
            snap.catalog_start,
            snap.catalog_pages,
            snap.catalog_len,
            snap.catalog_gen(),
        )?;
        let (catalog, _, _) = apply_delta_chain(&mut self.pager, catalog, snap.delta_head())?;
        // FMT-9c.2: the restored catalog is written whole.
        self.catalog_rewrite = true;
        let ann = load_index(
            &mut self.pager,
            snap.index_start,
            snap.index_pages,
            snap.index_len,
            snap.index_gen(),
            self.dimensions,
        )?;
        let mut ann = ann;
        if self.is_v9() {
            self.reclaim_for_restore(&catalog);
            if let Some(a) = ann.as_mut() {
                apply_index_chain(&mut self.pager, a, snap.index_delta_head())?;
                a.enable_log();
            }
            self.index_rebase = true;
            // FMT-9d: the snapshot's BM25 segments (quarantined while it's
            // retained) describe its documents.
            let bptr = snap.gens.map_or(RunPtr::default(), |g| tuple_ptr(g.bm25));
            let manifest = load_bm25_manifest(&mut self.pager, bptr)?;
            // Its runs come back off the free list; the current ones it
            // doesn't share are freed, and the header points at its run.
            let runs = |ptr: RunPtr, m: &Bm25Manifest| {
                let mut v: Vec<(u64, u64)> = m.segments.iter().map(|t| (t.0, t.1)).collect();
                if !ptr.is_empty() {
                    v.push((ptr.start, ptr.pages));
                }
                v
            };
            let then = runs(bptr, &manifest);
            let now = runs(self.header.bm25, &self.bm25.manifest);
            self.pending_free.retain(|r| !then.contains(r));
            for &(p, c) in &then {
                self.free.unfree(p, c);
            }
            for r in now {
                if !then.contains(&r) {
                    self.release_pages(r.0, r.1);
                }
            }
            self.header.bm25 = bptr;
            self.free_dirty = true;
            self.bm25 = Bm25State {
                manifest,
                ..Bm25State::default()
            };
        }
        self.index = build_id_index(&catalog);
        self.catalog = catalog;
        // FMT-9b: the column and the packed pages described the catalog
        // being replaced.
        self.col = VecColumn::from_catalog(&self.catalog);
        self.recs = RecPages::from_catalog(&self.catalog);
        self.ann = ann;
        self.ann_unloaded = false;
        // RB-015.1: the restored index replaces a damaged one.
        self.index_repair = false;
        // The handle caches describe the catalog being replaced.
        self.key_index = None;
        self.superseded = None;
        self.layers = None;
        self.agent_set = None;
        // PERF-1: the snapshot's index may predate its catalog; bring it up
        // to date before it's persisted again.
        let snap_index_gen = snap.index_gen().max(snap.index_delta_head().gen);
        self.reconcile_ann_with_catalog(snap.index_start, snap_index_gen)?;
        // Re-commit as a fresh transaction: crash-safe, and itself recorded
        // as a new snapshot so a restore can always be undone.
        self.dirty_catalog = true;
        self.dirty_index = true;
        self.index_persist.forced = true;
        // v0.22.0 (RB-021.1): Snapshot excludes cache_dir so _mnemo.sync stays
        // intact and local_seq never rolls backward; reset export_cursor and
        // exported tracking so restored live records re-export under local_seq + 1.
        if let Some(mut sync) = self.read_sync_state()? {
            sync.on_snapshot_restore();
            self.write_sync_state(&sync)?;
        }
        self.flush()
    }

    /// FMT-9c / v0.33.0: v9 snapshot retention, applied to the staged manifest
    /// (the new snapshot already appended):
    /// - [`SnapshotRetention::TimeBucketed`] (default): keep the newest
    ///   `max_snapshots` dense, plus at most 1 snapshot per UTC hour within
    ///   24 h, 1 per UTC day within 7 d, and 1 per UTC week within 30 d.
    /// - [`SnapshotRetention::FixedWindow`]: keep the newest `max_snapshots`
    ///   plus every snapshot younger than 24 h.
    ///
    /// Both policies then drop the oldest while retained snapshots pin more
    /// than a quarter of the file's live pages (with a floor of
    /// [`V9_PIN_FLOOR_PAGES`] = 1 MiB). The newest snapshot always stays.
    ///
    /// An explicit count (`set_max_snapshots`, or a non-default
    /// `MnemoConfig::max_snapshots`) replaces the policy: exactly the
    /// newest `n` are kept (`0` keeps all), whatever they pin.
    pub(super) fn apply_retention(&self, manifest: &mut Vec<Snapshot>, extra: u64) {
        if self.snapshot_cap_explicit {
            if self.max_snapshots > 0 {
                while manifest.len() > self.max_snapshots {
                    manifest.remove(0);
                }
            }
            return;
        }
        let now = memory::now_secs();
        if self.max_snapshots > 0 {
            match self.snapshot_retention {
                SnapshotRetention::TimeBucketed => {
                    Self::prune_time_bucketed(manifest, self.max_snapshots, now);
                }
                SnapshotRetention::FixedWindow => {
                    while manifest.len() > self.max_snapshots
                        && now - manifest[0].created_at > V9_SNAPSHOT_KEEP_SECS
                    {
                        manifest.remove(0);
                    }
                }
            }
        }
        let live_pages = self.header.next_page.saturating_sub(self.free.pages());
        let cap = (live_pages / 4).max(V9_PIN_FLOOR_PAGES);
        while manifest.len() > 1 {
            let pinned = self.free.pinned_pages(manifest[0].txn_id) + extra;
            if pinned <= cap {
                break;
            }
            manifest.remove(0);
        }
    }

    /// Time-Machine-style time-bucketed pruning over `manifest` (chronological
    /// order, newest last): preserves the newest `keep_recent` snapshots
    /// verbatim and thins older snapshots to at most 1 per UTC hour (`<= 24 h`),
    /// 1 per UTC day (`<= 7 d`), and 1 per UTC week (`<= 30 d`).
    fn prune_time_bucketed(manifest: &mut Vec<Snapshot>, keep_recent: usize, now: i64) {
        if manifest.len() <= keep_recent {
            return;
        }
        let split = manifest.len() - keep_recent;
        let mut kept_older = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for s in manifest[..split].iter().rev() {
            let age = now.saturating_sub(s.created_at).max(0);
            let bucket = if age <= V9_SNAPSHOT_KEEP_SECS {
                Some((0u8, s.created_at.div_euclid(3600)))
            } else if age <= V9_SNAPSHOT_DAILY_SECS {
                Some((1u8, s.created_at.div_euclid(86_400)))
            } else if age <= V9_SNAPSHOT_WEEKLY_SECS {
                Some((2u8, s.created_at.div_euclid(7 * 86_400)))
            } else {
                None
            };
            if let Some(key) = bucket {
                if seen.insert(key) {
                    kept_older.push(s.clone());
                }
            }
        }
        kept_older.reverse();
        let tail = manifest.split_off(split);
        manifest.clear();
        manifest.extend(kept_older);
        manifest.extend(tail);
    }

    /// FMT-9 (a): a restore makes the snapshot's records live again and the
    /// current ones (those the snapshot doesn't have) dead. The snapshot's
    /// record runs may be on the free list (freed after the snapshot, and
    /// quarantined while it's retained), so they come back off it, and off
    /// this transaction's pending frees; the current runs it doesn't share
    /// are freed by the restoring commit.
    pub(super) fn reclaim_for_restore(&mut self, restored: &[CatalogEntry]) {
        // Record runs, deduplicated (FMT-9b.2: packed records share a page);
        // rows still waiting to be packed own no page yet.
        let runs = |cat: &[CatalogEntry]| -> std::collections::BTreeMap<u64, u64> {
            cat.iter()
                .filter(|e| !e.deleted && e.start_page != 0)
                .map(|e| (e.start_page, e.page_count as u64))
                .collect()
        };
        let live_then = runs(restored);
        let live_now = runs(&self.catalog);
        let overlaps = |p: u64, c: u64| {
            live_then
                .range(..p + c)
                .next_back()
                .is_some_and(|(&q, &n)| q + n > p)
        };
        let dying: Vec<(u64, u64)> = live_now
            .iter()
            .filter(|(p, _)| !live_then.contains_key(p))
            .map(|(&p, &c)| (p, c))
            .collect();
        // FMT-9b: vector pages hold many rows, so they're compared as a
        // set: the snapshot's come back, the current ones it lacks go.
        let vec_then: std::collections::BTreeSet<u64> = restored
            .iter()
            .filter(|e| !e.deleted)
            .filter_map(|e| e.v9.map(|r| r.vec_page))
            .filter(|&p| p != 0)
            .collect();
        let vec_dying: Vec<u64> = self
            .col
            .page_rows
            .keys()
            .copied()
            .filter(|p| !vec_then.contains(p))
            .collect();
        self.pending_free
            .retain(|&(p, c)| !(overlaps(p, c) || (c == 1 && vec_then.contains(&p))));
        for (&p, &c) in &live_then {
            self.free.unfree(p, c);
        }
        for &p in &vec_then {
            self.free.unfree(p, 1);
        }
        for (p, c) in dying {
            self.release_pages(p, c);
        }
        for p in vec_dying {
            self.release_pages(p, 1);
        }
        self.col.sentinel_page = None;
        self.free_dirty = true;
    }

    /// Restore the database to the snapshot produced by transaction `txn_id`.
    ///
    /// The restore is itself a new committed transaction (and a new
    /// snapshot), so it is crash-safe and reversible — restoring forward to a
    /// later snapshot afterwards works just as well.
    pub fn restore_to(&mut self, txn_id: u64) -> Result<SnapshotInfo> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let snap = self
            .manifest
            .iter()
            .find(|s| s.txn_id == txn_id)
            .cloned()
            .ok_or_else(|| {
                let oldest = self.manifest.iter().map(|s| s.txn_id).min();
                match oldest {
                    Some(o) if self.is_v9() && txn_id < o => MnemoError::NotFound(format!(
                        "snapshot for transaction {txn_id}: older than the retention window \
                         (the newest {} snapshots plus time-bucketed history, with at most a \
                         quarter of the file pinned); the oldest kept is {o}",
                        self.max_snapshots
                    )),
                    _ => MnemoError::NotFound(format!("snapshot for transaction {txn_id}")),
                }
            })?;
        self.apply_snapshot(&snap)?;
        Ok(SnapshotInfo {
            txn_id: snap.txn_id,
            created_at: snap.created_at,
            memory_count: snap.memory_count,
        })
    }

    /// Restore the database to the latest snapshot committed at or before
    /// `unix_secs`. Returns [`MnemoError::NotFound`] if no snapshot is that
    /// old. Like [`Mnemo::restore_to`], the restore is a new transaction.
    pub fn restore_to_time(&mut self, unix_secs: i64) -> Result<SnapshotInfo> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let snap = self
            .manifest
            .iter()
            .filter(|s| s.created_at <= unix_secs)
            .max_by_key(|s| s.txn_id)
            .cloned()
            .ok_or_else(|| {
                MnemoError::NotFound(format!("no snapshot at or before time {unix_secs}"))
            })?;
        self.apply_snapshot(&snap)?;
        Ok(SnapshotInfo {
            txn_id: snap.txn_id,
            created_at: snap.created_at,
            memory_count: snap.memory_count,
        })
    }
}

/// v0.24.0 (`REV-018.2`, `REV-027.3`): how a record changed between two
/// retained snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotDiffKind {
    /// Record exists in `txn_b` but not `txn_a`.
    Added,
    /// Record exists in both snapshots and changed content, metadata,
    /// importance, type, or TTL.
    Modified,
    /// Record was live in `txn_a` and gained `_mnemo.superseded_by` in `txn_b`.
    Superseded,
    /// Record existed in `txn_a` and was deleted by `txn_b`.
    Deleted,
}

/// v0.24.0 (`REV-018.2`, `REV-027.3`): one per-record summary row returned by
/// [`Mnemo::snapshot_diff`].
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct SnapshotDiffEntry {
    /// Record ULID.
    pub id: Ulid,
    /// Kind of change between `txn_a` and `txn_b`.
    pub change: SnapshotDiffKind,
    /// Logical kind (`fact`, `turn`, `essence`, `task`, `message`, `finding`, …).
    pub kind: String,
    /// Optional explicit key, task slug, finding id, or thread id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_or_slug: Option<String>,
    /// Visibility level (`public`, `team`, or `private`).
    pub visibility: String,
    /// Clipped single-line content preview (`<= 140` bytes).
    pub snippet: String,
}

/// v0.24.0 (`REV-018.2`, `REV-027.3`): privacy-safe summary of changes between
/// retained snapshots `txn_a` and `txn_b`.
#[derive(Clone, Debug, serde::Serialize)]
#[non_exhaustive]
pub struct SnapshotDiff {
    /// Starting snapshot transaction id.
    pub txn_a: u64,
    /// Ending snapshot transaction id.
    pub txn_b: u64,
    /// Number of visible added records.
    pub added: usize,
    /// Number of visible modified records.
    pub modified: usize,
    /// Number of visible records marked superseded.
    pub superseded: usize,
    /// Number of visible deleted records.
    pub deleted: usize,
    /// Count of private records omitted because `include_private` was `false`.
    pub private_omitted: usize,
    /// Whether private records were included in `entries`.
    pub include_private: bool,
    /// Per-record diff summary rows in deterministic ULID order.
    pub entries: Vec<SnapshotDiffEntry>,
}

fn snapshot_diff_entry(m: &Memory, change: SnapshotDiffKind) -> SnapshotDiffEntry {
    let meta_str = |k: &str| {
        m.metadata
            .get(k)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let kind = meta_str(MNEMO_META_KIND).unwrap_or_else(|| "fact".to_string());
    let key_or_slug = meta_str(MNEMO_META_KEY)
        .or_else(|| meta_str(crate::memory::MNEMO_META_SLUG))
        .or_else(|| meta_str(crate::memory::MNEMO_META_FINDING_ID))
        .or_else(|| meta_str(MNEMO_META_THREAD));
    let visibility = crate::memory::visibility_of(m).to_string();
    let snippet = super::threads::one_line_clipped(&m.content, 140);
    SnapshotDiffEntry {
        id: m.id,
        change,
        kind,
        key_or_slug,
        visibility,
        snippet,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(txn_id: u64, created_at: i64) -> Snapshot {
        Snapshot {
            txn_id,
            created_at,
            catalog_start: 1,
            catalog_pages: 1,
            catalog_len: 1,
            index_start: 0,
            index_pages: 0,
            index_len: 0,
            memory_count: txn_id,
            gens: None,
        }
    }

    #[test]
    fn time_bucketed_pruning_keeps_recent_hourly_daily_weekly_and_drops_expired() {
        let now: i64 = 1_800_000_000;
        let mut manifest = Vec::new();
        let mut txn = 1u64;
        // > 30 days old: should be pruned.
        manifest.push(snap(txn, now - 40 * 86_400));
        txn += 1;
        // Two snapshots in the same week bucket (15d & 14d ago within same 7d bucket).
        let wk_base = ((now - 14 * 86_400) / (7 * 86_400)) * (7 * 86_400);
        let wk_old = txn;
        manifest.push(snap(txn, wk_base + 100));
        txn += 1;
        let wk_new = txn;
        manifest.push(snap(txn, wk_base + 200));
        txn += 1;
        // Two snapshots in the same day bucket (~3 days ago).
        let day_base = ((now - 3 * 86_400) / 86_400) * 86_400;
        let day_old = txn;
        manifest.push(snap(txn, day_base + 100));
        txn += 1;
        let day_new = txn;
        manifest.push(snap(txn, day_base + 500));
        txn += 1;
        // Three snapshots in the same hour bucket (~5 hours ago).
        let hr_base = ((now - 5 * 3600) / 3600) * 3600;
        let hr_old = txn;
        manifest.push(snap(txn, hr_base + 10));
        txn += 1;
        manifest.push(snap(txn, hr_base + 20));
        txn += 1;
        let hr_new = txn;
        manifest.push(snap(txn, hr_base + 30));
        txn += 1;
        // 16 newest snapshots within the last minute (kept dense).
        let recent_start = txn;
        for i in 0..16 {
            manifest.push(snap(txn, now - 60 + i));
            txn += 1;
        }
        let latest = txn - 1;

        Mnemo::prune_time_bucketed(&mut manifest, 16, now);
        let ids: Vec<u64> = manifest.iter().map(|s| s.txn_id).collect();
        assert!(!ids.contains(&1), ">30d snapshot pruned");
        assert!(!ids.contains(&wk_old));
        assert!(ids.contains(&wk_new), "newest in week bucket kept");
        assert!(!ids.contains(&day_old));
        assert!(ids.contains(&day_new), "newest in day bucket kept");
        assert!(!ids.contains(&hr_old));
        assert!(ids.contains(&hr_new), "newest in hour bucket kept");
        for id in recent_start..=latest {
            assert!(ids.contains(&id), "recent snapshot {id} kept dense");
        }
        assert_eq!(*ids.last().unwrap(), latest, "latest always kept");
        assert_eq!(ids.len(), 19, "16 recent + 1 hour + 1 day + 1 week");
    }
}
