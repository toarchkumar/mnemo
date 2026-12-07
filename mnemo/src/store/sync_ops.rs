//! Engine-level encrypted sync lifecycle and chunked export (`v0.22.0` step 2:
//! `RB-021.1..5`, `RB-021.7`, `REV-024.1`, `REV-024.2`, `REV-024.3`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use ulid::Ulid;
use zeroize::Zeroizing;

use super::backup::{normalised, plain};
use super::merge::{older_delete_id, place_new};
use super::*;
use crate::memory::{
    visibility_of, MNEMO_META_KIND_CLAIM, MNEMO_META_KIND_MESSAGE, MNEMO_META_KIND_PRESENCE,
};
use crate::sync::envelope::{
    seal_envelope, EnvelopeEmbedder, EnvelopeHeader, EnvelopePayload, EnvelopeRecord,
    ENVELOPE_FLAGS_V1, ENVELOPE_TARGET_UNCOMPRESSED_BYTES, ENVELOPE_VERSION,
};
use crate::sync::state::{compute_origin_hash, group_prefix, id_hex, SyncState, SyncStateInfo};

/// Options for [`Mnemo::sync_init`].
#[derive(Clone, Debug, Default)]
pub struct SyncInitOptions {
    /// Optional human-readable label for this replica (encrypted inside the
    /// brain and its exported envelopes).
    pub device_label: Option<String>,
    /// Optional local-only default sync directory (`REV-024.1`).
    pub default_dir: Option<PathBuf>,
    /// Allow `default_dir` inside a git working tree (for a dedicated private
    /// git sync repo, `REV-024.2`). `.git/` internals are still unconditionally
    /// refused.
    pub allow_git_repo: bool,
}

/// Report returned by [`Mnemo::sync_init`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncInitReport {
    /// Secret-free snapshot of the initialized sync state.
    pub state: SyncStateInfo,
    /// Number of older-build markerless deleted catalog rows materialized into
    /// deterministic tombstones during initialization (`RB-021.4`).
    pub markerless_tombstones_added: usize,
}

/// Options for [`Mnemo::sync_clone`] (`REV-024.1`).
#[derive(Clone, Debug, Default)]
pub struct SyncCloneOptions {
    /// Optional human-readable device label for the newly cloned replica.
    pub device_label: Option<String>,
}

/// Report returned by [`Mnemo::sync_clone`] (`REV-024.1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCloneReport {
    /// Path where the checked cloned replica was written.
    pub path: PathBuf,
    /// Size of the cloned `.mnemo` file in bytes.
    pub bytes: u64,
    /// Number of live records verified in the clone (`verify_report`).
    pub records: usize,
    /// Secret-free sync state written into the clone (fresh `replica_id`,
    /// `local_seq = 0`, seeded `version_vector`, `origin_status = Unbound`).
    pub state: SyncStateInfo,
}

/// Options for [`Mnemo::sync_new_replica`] (`RB-021.5`).
#[derive(Clone, Debug, Default)]
pub struct SyncNewReplicaOptions {
    /// Optional new device label for this replica. When `None`, clears any
    /// inherited label from the copied source.
    pub device_label: Option<String>,
}

/// Report returned by [`Mnemo::sync_new_replica`] and [`Mnemo::sync_rebind`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReplicaReport {
    /// 32-char lowercase hex replica ID before the operation.
    pub previous_replica_id: String,
    /// Secret-free sync state after the operation.
    pub state: SyncStateInfo,
}

/// Which records [`Mnemo::sync_export`] selects for export.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SyncSince {
    /// Incremental export: export only local writes and deletions not already
    /// tracked in `exported` or `imported` (`RB-021.4`).
    #[default]
    Auto,
    /// Full export: export every syncable live record regardless of cursors.
    All,
    /// Export relative to a peer's supplied version vector (32-char lowercase
    /// hex keys). If the peer has not yet seen this replica's `local_seq`,
    /// exports all syncable records; otherwise behaves as [`SyncSince::Auto`].
    Vector(BTreeMap<String, u64>),
}

/// Options for [`Mnemo::sync_export`].
#[derive(Clone, Debug, Default)]
pub struct SyncExportOptions {
    /// Selection mode for records to export (defaults to [`SyncSince::Auto`]).
    pub since: SyncSince,
    /// Allow exporting into a directory inside a git working tree (for a
    /// dedicated private git sync repo, `REV-024.2`). `.git/` internals are
    /// always refused.
    pub allow_git_repo: bool,
    /// Optional target maximum uncompressed payload bytes per envelope chunk.
    /// Defaults to 8 MiB (`ENVELOPE_TARGET_UNCOMPRESSED_BYTES`) and is clamped
    /// to `[1024, ENVELOPE_TARGET_UNCOMPRESSED_BYTES]`.
    pub max_chunk_bytes: Option<usize>,
}

/// Summary of one `MNSYNC1` envelope written by [`Mnemo::sync_export`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedEnvelopeInfo {
    /// Final immutable path (`<DIR>/<group_prefix>/<replica_hex>-<seq:08>.mnsync`).
    pub path: PathBuf,
    /// 1-based monotonic sequence number assigned to this envelope.
    pub seq: u64,
    /// Single visibility scope carried inside this envelope (`public`, `team`, or `private`).
    pub visibility: String,
    /// Number of records (including tombstones) packed into this envelope.
    pub records: usize,
    /// Power-of-two sealed size on disk in bytes (`[4096, 64 MiB]`).
    pub sealed_bytes: usize,
    /// Uncompressed MessagePack payload size in bytes.
    pub uncompressed_bytes: usize,
    /// Zstd-compressed payload size in bytes.
    pub compressed_bytes: usize,
}

/// Report returned by [`Mnemo::sync_export`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncExportReport {
    /// Sync root directory used for this export.
    pub dir: PathBuf,
    /// Group subdirectory (`<dir>/<group_prefix>`).
    pub group_dir: PathBuf,
    /// 16-char lowercase hex group directory prefix.
    pub group_prefix: String,
    /// 32-char lowercase hex local replica ID.
    pub replica_id: String,
    /// Envelopes written in sequence order (empty when nothing needed export).
    pub envelopes: Vec<ExportedEnvelopeInfo>,
    /// Total records exported across all written envelopes.
    pub records_exported: usize,
    /// Markerless deleted catalog rows materialized into tombstones before export.
    pub markerless_tombstones_added: usize,
    /// Local sequence number after the export.
    pub local_seq: u64,
    /// `true` when an unbound clone/merged brain bound its origin hash on this export.
    pub bound_on_export: bool,
}

/// Minimum allowed custom `max_chunk_bytes` override.
const MIN_CHUNK_TARGET_BYTES: usize = 1024;

impl Mnemo {
    /// Return a secret-free snapshot of this brain's sync configuration and
    /// cursors (`None` if sync has not been initialized). Safe on read-only
    /// handles; never exposes `group_key`.
    pub fn sync_state_info(&mut self) -> Result<Option<SyncStateInfo>> {
        let Some(state) = self.read_sync_state()? else {
            return Ok(None);
        };
        state.to_info(&self.path).map(Some)
    }

    /// Initialize encrypted sync on this brain (`v0.22.0`, `RB-021.1..2`,
    /// `RB-021.4`, `REV-024.1`).
    ///
    /// Materializes any older-build markerless deleted catalog rows into
    /// deterministic tombstones, mints a fresh CSPRNG `group_id`, 256-bit
    /// `group_key`, and `replica_id`, binds `bound_origin_hash` to this path
    /// and host, persists `_mnemo.sync`, and flushes.
    pub fn sync_init(&mut self, opts: &SyncInitOptions) -> Result<SyncInitReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        if !self.is_v9() {
            return Err(MnemoError::Invalid(
                "sync requires format v9: run `mnemo compact` on this brain first".into(),
            ));
        }
        if self.read_sync_state()?.is_some() {
            return Err(MnemoError::Invalid(
                "sync is already initialized on this brain (use `mnemo sync status`, \
                 `mnemo sync new-replica`, or `mnemo sync set-dir`)"
                    .into(),
            ));
        }
        let default_dir = match &opts.default_dir {
            Some(d) => Some(
                validate_sync_dir(d, opts.allow_git_repo)?
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => None,
        };
        let markerless_tombstones_added = self.materialize_markerless_deletes()?;
        let state = SyncState::new_group(opts.device_label.clone(), default_dir, &self.path)?;
        let info = state.to_info(&self.path)?;
        self.write_sync_state(&state)?;
        self.flush()?;
        Ok(SyncInitReport {
            state: info,
            markerless_tombstones_added,
        })
    }

    /// Write a checked, ready-to-transfer replica copy of this synced brain at
    /// `out_path` (`REV-024.1`).
    ///
    /// The clone inherits the sync group (`group_id`, `group_key`, `key_epoch`)
    /// with a fresh `replica_id`, `local_seq = 0`, `version_vector` seeded with
    /// this replica's `local_seq`, `default_dir = None`, and
    /// `bound_origin_hash = None` so the receiving machine binds cleanly on its
    /// first sync without tripping the copy-file guard.
    ///
    /// Never overwrites an existing file at `out_path` (placed via `place_new`
    /// after `verify_report` passes on the temp copy).
    pub fn sync_clone(
        &mut self,
        out_path: impl AsRef<Path>,
        opts: &SyncCloneOptions,
    ) -> Result<SyncCloneReport> {
        let out_path = out_path.as_ref();
        let refuse = |why: String| MnemoError::Invalid(format!("sync clone refused: {why}"));
        if !self.pager.has_file() {
            return Err(refuse(
                "a shared-mode handle can clone only inside one of its calls".into(),
            ));
        }
        let Some(src_state) = self.read_sync_state()? else {
            return Err(refuse(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };
        if std::fs::symlink_metadata(out_path).is_ok() {
            return Err(refuse(format!(
                "the destination {} already exists (remove it or choose a new path)",
                out_path.display()
            )));
        }
        if paths_refer_to_same_file(&self.path, out_path).unwrap_or(false) {
            return Err(refuse(format!(
                "the destination {} is this brain itself",
                out_path.display()
            )));
        }
        let norm_out = normalised(out_path)?;
        if path_contains_dot_git(&norm_out) {
            return Err(refuse(format!(
                "{} is inside a .git directory",
                norm_out.display()
            )));
        }
        if let Some(parent) = norm_out.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                return Err(refuse(format!(
                    "parent directory {} does not exist",
                    parent.display()
                )));
            }
        }

        // Flush any local writes and materialize markerless deletes before copying.
        if !self.read_only {
            let added = self.materialize_markerless_deletes()?;
            if added > 0 || self.dirty_catalog || self.dirty_cache || self.dirty_index {
                self.flush()?;
            }
        }

        // Copy raw locked bytes to a sibling temp file (mode 600 on Unix).
        let (tmp, mut out) = {
            let mut attempt = 0;
            loop {
                let tmp = temp_sibling(&norm_out, "sync-clone");
                match owner_only(OpenOptions::new().write(true).create_new(true)).open(&tmp) {
                    Ok(out) => break (tmp, out),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AlreadyExists
                            && attempt + 1 < TEMP_NAME_ATTEMPTS =>
                    {
                        attempt += 1;
                    }
                    Err(e) => return Err(MnemoError::Io(e)),
                }
            }
        };

        let copy_res = (|| -> Result<()> {
            let src = self.pager.file_mut();
            src.seek(SeekFrom::Start(0))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
            }
            out.sync_all()?;
            crate::bump_fsync();
            Ok(())
        })();
        drop(out);

        let clone_state = src_state.for_clone(opts.device_label.clone(), memory::now_secs());
        let dek = Zeroizing::new(*self.pager.dek());
        let kdf = self.kdf;

        let prepared = copy_res.and_then(|()| {
            let mut file = open_with_lock(&tmp, true, Create::No)?;
            let header = read_header_from(&mut file)?;
            let mut copy = Mnemo::from_locked(tmp.clone(), file, header, dek, kdf, false)?;
            copy.write_sync_state(&clone_state)?;
            copy.flush()?;
            let records = copy.verify_report()?.records;
            copy.close()?;
            let bytes = std::fs::metadata(&tmp)?.len();
            place_new(&tmp, &norm_out)?;
            let _ = std::fs::remove_file(&tmp);
            fsync_parent(&norm_out);
            Ok((bytes, records))
        });

        let (bytes, records) = match prepared {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(match e {
                    MnemoError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists => refuse(
                        format!("the destination {} already exists", norm_out.display()),
                    ),
                    other => other,
                });
            }
        };

        let state_info = clone_state.to_info(&norm_out)?;
        Ok(SyncCloneReport {
            path: norm_out,
            bytes,
            records,
            state: state_info,
        })
    }

    /// Mint a fresh replica identity for a copied brain (`RB-021.5`,
    /// `REV-024.1`).
    ///
    /// Seeds `version_vector[R_old] = max(..., old_local_seq)` so the new
    /// replica never re-imports or stalls on envelopes already emitted by the
    /// source copy, moves `exported` into `imported` so already-published
    /// records aren't re-exported, clears `default_dir`, binds
    /// `bound_origin_hash` to this path and host, and flushes.
    pub fn sync_new_replica(&mut self, opts: &SyncNewReplicaOptions) -> Result<SyncReplicaReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let Some(mut state) = self.read_sync_state()? else {
            return Err(MnemoError::Invalid(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };
        let prev_id = state.replica_id;
        let prev_hex = id_hex(&prev_id);
        let prev_seq = state.local_seq;
        let prev_label = state.device_label.clone();

        if prev_seq > 0 {
            let entry = state.version_vector.entry(prev_hex.clone()).or_insert(0);
            *entry = (*entry).max(prev_seq);
            if let Some(lbl) = prev_label {
                state.peer_labels.insert(
                    prev_hex.clone(),
                    crate::sync::state::PeerMeta {
                        label: Some(lbl),
                        last_imported_at: Some(memory::now_secs()),
                    },
                );
            }
        }
        for (id, ver) in std::mem::take(&mut state.exported) {
            state.imported.insert(id, ver);
        }

        let mut new_id = crypto::random_sync_id();
        while new_id == prev_id {
            new_id = crypto::random_sync_id();
        }
        state.replica_id = new_id;
        state.local_seq = 0;
        state.self_tags.clear();
        state.device_label = opts.device_label.clone();
        state.default_dir = None;
        state.export_cursor = 0;
        state.bound_origin_hash = Some(compute_origin_hash(
            &state.group_id,
            &state.replica_id,
            &self.path,
        )?);

        let info = state.to_info(&self.path)?;
        self.write_sync_state(&state)?;
        self.flush()?;
        Ok(SyncReplicaReport {
            previous_replica_id: prev_hex,
            state: info,
        })
    }

    /// Rebind `bound_origin_hash` to this brain's current canonical path and
    /// host after the single brain file was moved or renamed (`RB-021.5`,
    /// `REV-024.1`).
    ///
    /// Keeps `replica_id`, `local_seq`, `self_tags`, and `version_vector`
    /// intact, clears `default_dir` (local-only sticky path), and flushes.
    pub fn sync_rebind(&mut self) -> Result<SyncReplicaReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let Some(mut state) = self.read_sync_state()? else {
            return Err(MnemoError::Invalid(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };
        let prev_hex = id_hex(&state.replica_id);
        state.bound_origin_hash = Some(compute_origin_hash(
            &state.group_id,
            &state.replica_id,
            &self.path,
        )?);
        state.default_dir = None;

        let info = state.to_info(&self.path)?;
        self.write_sync_state(&state)?;
        self.flush()?;
        Ok(SyncReplicaReport {
            previous_replica_id: prev_hex,
            state: info,
        })
    }

    /// Set or clear the local-only sticky sync directory stored in `_mnemo.sync`
    /// (`REV-024.1`, `REV-024.2`).
    pub fn sync_set_dir(
        &mut self,
        dir: Option<&Path>,
        allow_git_repo: bool,
    ) -> Result<Option<PathBuf>> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        let Some(mut state) = self.read_sync_state()? else {
            return Err(MnemoError::Invalid(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };
        ensure_origin_bound(&mut state, &self.path)?;
        let saved = match dir {
            Some(d) => {
                let valid = validate_sync_dir(d, allow_git_repo)?;
                state.default_dir = Some(valid.to_string_lossy().into_owned());
                Some(valid)
            }
            None => {
                state.default_dir = None;
                None
            }
        };
        self.write_sync_state(&state)?;
        self.flush()?;
        Ok(saved)
    }

    /// Export unexported local changes as chunked, power-of-two padded,
    /// AES-256-GCM authenticated `MNSYNC1` envelopes under
    /// `<DIR>/<group_prefix>/<replica_hex>-<seq:08>.mnsync`
    /// (`RB-021.3`, `RB-021.4`, `RB-021.5`, `RB-021.7`, `REV-024.1`, `REV-024.2`).
    pub fn sync_export(
        &mut self,
        dir: Option<&Path>,
        opts: &SyncExportOptions,
    ) -> Result<SyncExportReport> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        if !self.is_v9() {
            return Err(MnemoError::Invalid(
                "sync export requires format v9: run `mnemo compact` on this brain first".into(),
            ));
        }
        let Some(mut state) = self.read_sync_state()? else {
            return Err(MnemoError::Invalid(
                "sync is not initialized on this brain; run `mnemo sync init` first".into(),
            ));
        };

        // RB-021.5 & REV-024.1: check bound_origin_hash BEFORE touching <DIR>
        // or writing any .mnsync envelope.
        let bound_on_export = ensure_origin_bound(&mut state, &self.path)?;

        // Resolve and validate target sync directory.
        let raw_dir: PathBuf = match dir {
            Some(d) => d.to_path_buf(),
            None => match &state.default_dir {
                Some(d) => PathBuf::from(d),
                None => {
                    return Err(MnemoError::Invalid(
                        "no sync directory given and no default_dir configured; \
                         pass a directory or run `mnemo sync set-dir <DIR>`"
                            .into(),
                    ));
                }
            },
        };
        let sync_dir = validate_sync_dir(&raw_dir, opts.allow_git_repo)?;
        let prefix = group_prefix(&state.group_id);
        let group_dir = sync_dir.join(&prefix);
        let rep_hex = id_hex(&state.replica_id);

        // RB-021.4 item 1: materialize older-build markerless deleted catalog
        // rows into deterministic tombstones so they persist and export.
        let markerless_tombstones_added = self.materialize_markerless_deletes()?;
        // RB-022.2: capture the catalog generation watermark BEFORE any
        // envelope flush so `export_cursor` advances only after every envelope
        // in this export has been written cleanly.
        let pre_export_gen = self.max_catalog_gen();

        // Decide whether this export is incremental or full.
        let full_export = match &opts.since {
            SyncSince::Auto => false,
            SyncSince::All => true,
            SyncSince::Vector(v) => v.get(&rep_hex).copied().unwrap_or(0) < state.local_seq,
        };

        // Collect syncable candidate records to export.
        let candidates = self.collect_export_records(&state, full_export)?;

        let target_chunk = opts
            .max_chunk_bytes
            .unwrap_or(ENVELOPE_TARGET_UNCOMPRESSED_BYTES)
            .clamp(MIN_CHUNK_TARGET_BYTES, ENVELOPE_TARGET_UNCOMPRESSED_BYTES);

        // Group by visibility scope (R-004.5) in deterministic order, then
        // group atomic units (turn parts + key slots) and chunk <= 8 MiB.
        let mut by_vis: BTreeMap<&'static str, Vec<(Memory, u64)>> = BTreeMap::new();
        for (m, ver) in candidates {
            let vis = match visibility_of(&m) {
                "public" => "public",
                "private" => "private",
                _ => "team",
            };
            by_vis.entry(vis).or_default().push((m, ver));
        }

        let dims = self.dimensions;
        let float_vectors = self.float_vectors();
        let embedder = self
            .embedder_identity()?
            .as_ref()
            .map(EnvelopeEmbedder::from);
        let sync_key = crypto::derive_sync_key(&state.group_id, &state.group_key, state.key_epoch);

        let mut planned_chunks: Vec<(&'static str, Vec<(Memory, u64)>)> = Vec::new();
        for vis in ["public", "team", "private"] {
            let Some(recs) = by_vis.remove(vis) else {
                continue;
            };
            if recs.is_empty() {
                continue;
            }
            let chunks = chunk_visibility_records(recs, dims, float_vectors, target_chunk)?;
            for chunk in chunks {
                planned_chunks.push((vis, chunk));
            }
        }

        let mut envelopes = Vec::new();
        let mut records_exported = 0usize;

        if !planned_chunks.is_empty() {
            // Ensure `<DIR>/<group_prefix>` exists (mode 700 on Unix).
            create_dir_700(&group_dir)?;

            let last_idx = planned_chunks.len() - 1;
            for (idx, (vis, chunk)) in planned_chunks.into_iter().enumerate() {
                let seq = state.local_seq.checked_add(1).ok_or_else(|| {
                    MnemoError::Invalid("sync local_seq overflow (u64::MAX reached)".into())
                })?;
                let nonce = crypto::random_nonce();
                let header = EnvelopeHeader {
                    version: ENVELOPE_VERSION,
                    flags: ENVELOPE_FLAGS_V1,
                    group_id: state.group_id,
                    key_epoch: state.key_epoch,
                    replica_id: state.replica_id,
                    seq,
                    nonce,
                };
                let mut env_records = Vec::with_capacity(chunk.len());
                for (m, _) in &chunk {
                    env_records.push(EnvelopeRecord::from_memory(m, dims, float_vectors)?);
                }
                let payload = EnvelopePayload {
                    schema_version: crate::sync::envelope::ENVELOPE_PAYLOAD_SCHEMA_VERSION,
                    visibility: vis.to_string(),
                    dimensions: dims as u32,
                    embedder: embedder.clone(),
                    float_vectors,
                    device_label: state.device_label.clone(),
                    since_vector: state.version_vector.clone(),
                    records: env_records,
                };
                let sealed = seal_envelope(&header, &payload, &sync_key)?;

                let dest = group_dir.join(format!("{rep_hex}-{seq:08}.mnsync"));
                write_envelope_immutable(&dest, &sealed.bytes)?;

                // Record durable state for this envelope immediately so a crash
                // mid-multi-chunk export never loses local_seq / self_tags / exported.
                state.local_seq = seq;
                state.self_tags.insert(seq, sealed.tag);
                for (m, ver) in &chunk {
                    state.exported.insert(m.id.to_string(), *ver);
                }
                // RB-022.2: do NOT advance `export_cursor` during intermediate
                // envelope flushes; advance it to `pre_export_gen` only after
                // all envelopes in this export have been written cleanly.
                if idx == last_idx {
                    state.export_cursor = pre_export_gen;
                }
                self.write_sync_state(&state)?;
                self.flush()?;

                let count = chunk.len();
                records_exported += count;
                envelopes.push(ExportedEnvelopeInfo {
                    path: dest,
                    seq,
                    visibility: vis.to_string(),
                    records: count,
                    sealed_bytes: sealed.bytes.len(),
                    uncompressed_bytes: sealed.uncompressed_bytes,
                    compressed_bytes: sealed.compressed_bytes,
                });
            }
        } else if bound_on_export || markerless_tombstones_added > 0 {
            // If nothing needed export, still persist origin binding or
            // materialized markerless tombstones if either changed.
            state.export_cursor = pre_export_gen;
            self.write_sync_state(&state)?;
            self.flush()?;
        }

        Ok(SyncExportReport {
            dir: sync_dir,
            group_dir,
            group_prefix: prefix,
            replica_id: rep_hex,
            envelopes,
            records_exported,
            markerless_tombstones_added,
            local_seq: state.local_seq,
            bound_on_export,
        })
    }

    /// Materialize older-build markerless deleted catalog rows into
    /// deterministic `older_delete_id` tombstones (`RB-021.4` item 1).
    pub(super) fn materialize_markerless_deletes(&mut self) -> Result<usize> {
        let mut live_ids: HashSet<u128> = HashSet::new();
        let mut deleted_ids: BTreeSet<u128> = BTreeSet::new();
        let mut tombstone_rows = Vec::new();
        for e in &self.catalog {
            if !e.deleted {
                live_ids.insert(e.id);
                let maybe_tomb = e.v9.is_none_or(|r| {
                    r.kind == super::records::ROW_KIND_COORDINATION
                        && r.memory_type == super::records::memory_type_code(MemoryType::Working)
                });
                if maybe_tomb {
                    tombstone_rows.push(e.clone());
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
        for e in &tombstone_rows {
            let m = self.read_memory(e)?;
            if is_tombstone(&m) {
                if let Some(target) = m
                    .metadata
                    .get(MNEMO_META_TOMBSTONE_OF)
                    .and_then(Value::as_str)
                    .and_then(|s| Ulid::from_string(s).ok())
                {
                    named.insert(target.0);
                }
            }
        }

        let sentinel = self.sentinel_vector();
        let mut added = 0usize;
        for d in deleted_ids {
            let tomb_id = older_delete_id(d);
            if named.contains(&d) || live_ids.contains(&tomb_id) {
                continue;
            }
            let secs = ((d >> 80) as u64 / 1000) as i64;
            let mut m = Memory::new(String::new(), MemoryType::Working, sentinel.clone())
                .with_scope(Scope::Shared);
            m.id = Ulid(tomb_id);
            m.created_at = secs;
            m.accessed_at = secs;
            m.access_count = 0;
            m.metadata = Map::new();
            m.metadata.insert(
                MNEMO_META_KIND.into(),
                Value::String(MNEMO_META_KIND_TOMBSTONE.into()),
            );
            m.metadata.insert(
                MNEMO_META_TOMBSTONE_OF.into(),
                Value::String(Ulid(d).to_string()),
            );
            self.put_existing(m)?;
            live_ids.insert(tomb_id);
            added += 1;
        }
        Ok(added)
    }

    fn max_catalog_gen(&self) -> u64 {
        self.catalog
            .iter()
            .filter(|e| !e.deleted)
            .map(|e| e.gen)
            .max()
            .unwrap_or(0)
            .max(self.header.wal_seq)
    }

    /// Collect all live syncable records that need to be exported under `state`
    /// and `full_export`.
    pub(super) fn collect_export_records(
        &mut self,
        state: &SyncState,
        full_export: bool,
    ) -> Result<Vec<(Memory, u64)>> {
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .cloned()
            .collect();
        let mut out = Vec::new();
        for e in &entries {
            let id_str = Ulid(e.id).to_string();
            // Fast skip on incremental export when this row's generation has not
            // moved since `export_cursor` AND we already know its synced version.
            // RB-022.2: never trust an `export_cursor` ahead of `header.wal_seq`
            // (e.g. a file compacted by an older build before cursor reset).
            if !full_export
                && state.export_cursor > 0
                && state.export_cursor <= self.header.wal_seq
                && e.gen <= state.export_cursor
                && (state.exported.contains_key(&id_str) || state.imported.contains_key(&id_str))
            {
                continue;
            }
            let m = self.read_memory(e)?;
            if !is_syncable_memory(&m) {
                continue;
            }
            let ver = sync_record_ver(&m);
            if !full_export
                && (state.exported.get(&id_str) == Some(&ver)
                    || state.imported.get(&id_str) == Some(&ver))
            {
                continue;
            }
            out.push((m, ver));
        }
        Ok(out)
    }
}

/// Read the `Header` directly from page 0 of an open locked file.
fn read_header_from(file: &mut LockedFile) -> Result<Header> {
    file.seek(SeekFrom::Start(0))?;
    let mut page0 = [0u8; PAGE_SIZE];
    file.read_exact(&mut page0)?;
    Header::from_page(&page0)
}

/// Whether `m` belongs to a record kind that syncs (`docs/design/sync.md` sec 3).
/// Excludes local-only coordination records (`message`, `claim`, `presence`).
pub(crate) fn is_syncable_memory(m: &Memory) -> bool {
    !matches!(
        meta_str(m, MNEMO_META_KIND),
        Some(MNEMO_META_KIND_MESSAGE | MNEMO_META_KIND_CLAIM | MNEMO_META_KIND_PRESENCE)
    )
}

/// Canonical per-record version fingerprint used for `exported`/`imported`
/// ping-pong tracking (`RB-021.4` item 2).
///
/// Uses `_mnemo.ver` directly for modern records whose hash matches their body,
/// and falls back to `version_hash(m)` for older-build unstamped records or
/// records mutated in place without updating `_mnemo.ver`.
pub(crate) fn sync_record_ver(m: &Memory) -> u64 {
    let h = super::records::version_hash(m);
    match m.metadata.get(MNEMO_META_VER).and_then(Value::as_u64) {
        Some(v) if (v & !super::records::VER_MERGED) == h => v,
        _ => h,
    }
}

/// Enforce `bound_origin_hash` (`RB-021.5`, `REV-024.1`).
/// Returns `Ok(true)` if an `Unbound` clone/merged brain was bound just now,
/// `Ok(false)` if already bound and matching, or `Err` naming both
/// `mnemo sync new-replica` and `mnemo sync rebind` on mismatch.
fn ensure_origin_bound(state: &mut SyncState, brain_path: &Path) -> Result<bool> {
    let current = compute_origin_hash(&state.group_id, &state.replica_id, brain_path)?;
    match state.bound_origin_hash {
        None => {
            state.bound_origin_hash = Some(current);
            Ok(true)
        }
        Some(bound) if bound == current => Ok(false),
        Some(_) => Err(MnemoError::Invalid(format!(
            "sync refused: this brain's path or host changed since replica {} was bound \
             (copy-file guard). If you copied this file to a second device or working copy, \
             run `mnemo sync new-replica [--label <NAME>]` first so it gets its own replica ID. \
             If you moved or renamed the only copy, run `mnemo sync rebind`.",
            id_hex(&state.replica_id)
        ))),
    }
}

/// Validate a sync directory path (`RB-021.7`, `REV-024.2`).
///
/// - Unconditionally refuses `.git` or any path inside `.git/` (even when
///   `allow_git_repo == true`).
/// - Refuses any path inside a git working tree unless `allow_git_repo == true`.
/// - Refuses an existing non-directory path.
/// - Never runs `SharedOptions` network-fs refusal (`RB-021.5`).
pub(crate) fn validate_sync_dir(dir: &Path, allow_git_repo: bool) -> Result<PathBuf> {
    let refuse = |why: String| MnemoError::Invalid(format!("sync directory refused: {why}"));
    let norm = normalised(dir)?;
    if path_contains_dot_git(&norm) {
        return Err(refuse(format!(
            "{} is inside a .git directory; sync envelopes must never be placed inside .git/",
            norm.display()
        )));
    }
    let mut probe = norm.as_path();
    while std::fs::symlink_metadata(probe).is_err() {
        probe = match probe.parent() {
            Some(p) => p,
            None => break,
        };
    }
    let resolved = std::fs::canonicalize(probe)?;
    if path_contains_dot_git(&resolved) {
        return Err(refuse(format!(
            "{} resolves inside a .git directory; sync envelopes must never be placed inside .git/",
            norm.display()
        )));
    }
    if !allow_git_repo {
        if let Some(top) = resolved
            .ancestors()
            .find(|a| std::fs::symlink_metadata(a.join(".git")).is_ok())
        {
            return Err(refuse(format!(
                "{} is inside a git working tree ({}), where envelopes could be committed; \
                 choose a folder outside git, or pass --allow-git-repo (allow_git_repo: true) \
                 for a dedicated private git sync repo",
                norm.display(),
                plain(top).display()
            )));
        }
    }
    if norm.exists() && !norm.is_dir() {
        return Err(refuse(format!("{} is not a directory", norm.display())));
    }
    Ok(norm)
}

pub(super) fn path_contains_dot_git(p: &Path) -> bool {
    p.components()
        .any(|c| matches!(c, Component::Normal(name) if name == ".git"))
}

fn create_dir_700(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)?;
    Ok(())
}

/// Write `bytes` to a sibling temp file, fsync, and place immutably at `dest`
/// via `place_new` (never overwriting an existing `.mnsync`, `RB-021.5`).
fn write_envelope_immutable(dest: &Path, bytes: &[u8]) -> Result<()> {
    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(MnemoError::Invalid(format!(
            "sync export refused: envelope {} already exists (refusing to overwrite an immutable \
             envelope; check if another copy shares this replica ID)",
            dest.display()
        )));
    }
    let (tmp, mut out) = {
        let mut attempt = 0;
        loop {
            let tmp = temp_sibling(dest, "mnsync");
            match owner_only(OpenOptions::new().write(true).create_new(true)).open(&tmp) {
                Ok(f) => break (tmp, f),
                Err(e)
                    if e.kind() == std::io::ErrorKind::AlreadyExists
                        && attempt + 1 < TEMP_NAME_ATTEMPTS =>
                {
                    attempt += 1;
                }
                Err(e) => return Err(MnemoError::Io(e)),
            }
        }
    };
    let write_res = (|| -> Result<()> {
        out.write_all(bytes)?;
        out.sync_all()?;
        crate::bump_fsync();
        Ok(())
    })();
    drop(out);
    let placed = write_res.and_then(|()| {
        place_new(&tmp, dest).map_err(|io| {
            if io.kind() == std::io::ErrorKind::AlreadyExists {
                MnemoError::Invalid(format!(
                    "sync export refused: envelope {} already exists (refusing to overwrite)",
                    dest.display()
                ))
            } else {
                MnemoError::Io(io)
            }
        })
    });
    let _ = std::fs::remove_file(&tmp);
    placed?;
    fsync_parent(dest);
    Ok(())
}

fn fsync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
            crate::bump_fsync();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Grouping key ensuring turn parts and key slots are never split across
/// envelopes (`RB-021.3`, `RB-021.4`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AtomicUnitKey {
    Turn(String, String),
    Slot(Option<String>, String),
    Single(u128),
}

fn unit_key_for(m: &Memory) -> AtomicUnitKey {
    if meta_str(m, MNEMO_META_KIND) == Some(MNEMO_META_KIND_TURN) {
        if let (Some(th), Some(tu)) = (
            meta_str(m, MNEMO_META_THREAD),
            meta_str(m, MNEMO_META_TURN_ID),
        ) {
            return AtomicUnitKey::Turn(th.to_string(), tu.to_string());
        }
    }
    if let Some(k) = meta_str(m, MNEMO_META_KEY) {
        let slot = Mnemo::key_slot_for(m, k);
        return AtomicUnitKey::Slot(slot.scope_owner, slot.key);
    }
    if is_tombstone(m) {
        if let Some(tk) = meta_str(m, MNEMO_META_TOMBSTONE_KEY) {
            let owner = meta_str(m, MNEMO_META_TOMBSTONE_OWNER).map(str::to_string);
            return AtomicUnitKey::Slot(owner, tk.to_string());
        }
        if let (Some(th), Some(tu)) = (
            meta_str(m, MNEMO_META_TOMBSTONE_THREAD),
            meta_str(m, MNEMO_META_TOMBSTONE_TURN),
        ) {
            return AtomicUnitKey::Turn(th.to_string(), tu.to_string());
        }
    }
    AtomicUnitKey::Single(m.id.0)
}

fn estimate_record_uncompressed_bytes(m: &Memory, dims: usize, float_vectors: bool) -> usize {
    let vec_bytes = dims * if float_vectors { 4 } else { 2 };
    let meta_bytes = serde_json::to_vec(&m.metadata).map_or(64, |v| v.len());
    // Named-map overhead per EnvelopeRecord is ~140 bytes.
    160 + m.content.len() + vec_bytes + meta_bytes + m.agent_id.len()
}

/// Partition records of one visibility scope into chunks targeting
/// `<= target_bytes` uncompressed, keeping all parts of each `(thread, turn_id)`
/// and all versions/tombstones of each key slot together (`RB-021.3`, `RB-021.4`).
fn chunk_visibility_records(
    records: Vec<(Memory, u64)>,
    dims: usize,
    float_vectors: bool,
    target_bytes: usize,
) -> Result<Vec<Vec<(Memory, u64)>>> {
    let mut grouped: BTreeMap<AtomicUnitKey, Vec<(Memory, u64)>> = BTreeMap::new();
    for item in records {
        let key = unit_key_for(&item.0);
        grouped.entry(key).or_default().push(item);
    }

    type ChunkUnit = (u128, usize, Vec<(Memory, u64)>);
    let mut units: Vec<ChunkUnit> = grouped
        .into_values()
        .map(|mut recs| {
            recs.sort_by_key(|(m, _)| m.id.0);
            let min_id = recs[0].0.id.0;
            let est: usize = recs
                .iter()
                .map(|(m, _)| estimate_record_uncompressed_bytes(m, dims, float_vectors))
                .sum();
            (min_id, est, recs)
        })
        .collect();
    units.sort_by_key(|(min_id, _, _)| *min_id);

    let mut chunks: Vec<Vec<(Memory, u64)>> = Vec::new();
    let mut cur: Vec<(Memory, u64)> = Vec::new();
    let mut cur_bytes = 256usize; // EnvelopePayload header overhead

    for (_, unit_bytes, unit_recs) in units {
        if !cur.is_empty() && cur_bytes.saturating_add(unit_bytes) > target_bytes {
            chunks.push(std::mem::take(&mut cur));
            cur_bytes = 256;
        }
        cur.extend(unit_recs);
        cur_bytes = cur_bytes.saturating_add(unit_bytes);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    Ok(chunks)
}

// === SharedMnemo wrappers =================================================

impl SharedMnemo {
    /// Return a secret-free snapshot of this brain's sync state (`None` if
    /// sync has not been initialized), inside a read window.
    pub fn sync_state_info(&mut self) -> Result<Option<SyncStateInfo>> {
        self.read(|db| db.sync_state_info())
    }

    /// Initialize encrypted sync on this brain ([`Mnemo::sync_init`]), inside
    /// a write window.
    pub fn sync_init(&mut self, opts: &SyncInitOptions) -> Result<SyncInitReport> {
        self.write(|db| db.sync_init(opts))
    }

    /// Write a checked, ready-to-transfer replica clone at `out_path`
    /// ([`Mnemo::sync_clone`]), inside a write window.
    pub fn sync_clone(
        &mut self,
        out_path: impl AsRef<Path>,
        opts: &SyncCloneOptions,
    ) -> Result<SyncCloneReport> {
        let out_path = out_path.as_ref().to_path_buf();
        self.write(|db| db.sync_clone(&out_path, opts))
    }

    /// Mint a fresh replica identity for a copied brain
    /// ([`Mnemo::sync_new_replica`]), inside a write window.
    pub fn sync_new_replica(&mut self, opts: &SyncNewReplicaOptions) -> Result<SyncReplicaReport> {
        self.write(|db| db.sync_new_replica(opts))
    }

    /// Rebind `bound_origin_hash` after moving or renaming a single brain
    /// ([`Mnemo::sync_rebind`]), inside a write window.
    pub fn sync_rebind(&mut self) -> Result<SyncReplicaReport> {
        self.write(|db| db.sync_rebind())
    }

    /// Set or clear the local-only sticky sync directory
    /// ([`Mnemo::sync_set_dir`]), inside a write window.
    pub fn sync_set_dir(
        &mut self,
        dir: Option<&Path>,
        allow_git_repo: bool,
    ) -> Result<Option<PathBuf>> {
        let dir = dir.map(Path::to_path_buf);
        self.write(|db| db.sync_set_dir(dir.as_deref(), allow_git_repo))
    }

    /// Export unexported local changes as chunked `MNSYNC1` envelopes
    /// ([`Mnemo::sync_export`]), inside a write window.
    ///
    /// Note (`RB-021.5`): `SharedOptions` network-filesystem refusal applies
    /// only to the local `.mnemo` brain path, never to the sync folder `dir`.
    pub fn sync_export(
        &mut self,
        dir: Option<&Path>,
        opts: &SyncExportOptions,
    ) -> Result<SyncExportReport> {
        let dir = dir.map(Path::to_path_buf);
        self.write(|db| db.sync_export(dir.as_deref(), opts))
    }
}
