//! Maintenance: export, rekey, verify, stats, and compaction (which also upgrades v8 files to v9).

use super::*;

impl Mnemo {
    /// Return the KDF (Argon2id) parameters this file currently uses to
    /// wrap its DEK. Needed by callers that want to [`rekey`] while
    /// keeping the file's original protection level (e.g. the Python
    /// binding's `rekey(fast=False)`, whose docstring promises exactly
    /// that). FIX-1 R-001.5.
    pub fn kdf_params(&self) -> KdfParams {
        self.kdf
    }

    /// Flush any pending writes, then stream the (encrypted) file to
    /// `dest` atomically: writes to a sibling temp file in `dest`'s
    /// parent directory, `sync_all`s it, renames onto `dest`, and
    /// fsyncs the parent directory on Unix so a crash never leaves a
    /// partial export.
    ///
    /// Refuses when `dest` resolves to the file this handle has open
    /// — that case would otherwise `File::create`-truncate the live
    /// database to 0 bytes (`fs::copy` on Unix reads *after* the
    /// `O_TRUNC`, so a naive export-to-self destroys the source).
    /// Unix: compares `(dev, ino)` of both paths via `MetadataExt`,
    /// catching symlinks and hard links. Windows: compares
    /// canonicalized paths. (The rename is no second line of defense:
    /// renaming over a file another handle holds open and locked
    /// succeeds on Windows too, as a 2026-11-13 CI probe showed.)
    ///
    /// Reads the bytes from the already-open file handle, not by
    /// `fs::copy`. On Windows that matters: `LockFileEx` locks are
    /// mandatory, so a second handle opened by `fs::copy` would fail
    /// while this writer still holds the lock.
    ///
    /// FIX-1 R-001.5 + R-002.2 part 3.
    pub fn export_encrypted(&mut self, dest: impl AsRef<Path>) -> Result<()> {
        let dest = dest.as_ref();

        // Step 1 — refuse export to the open file itself. We compare
        // by identity, not string, so symlinks and hard links to
        // `self.path` are caught too. The check runs before any flush
        // so a self-targeted export is a pure no-op.
        if paths_refer_to_same_file(&self.path, dest).unwrap_or(false) {
            return Err(MnemoError::Invalid(format!(
                "export_encrypted refuses to overwrite the open database at {}",
                dest.display()
            )));
        }

        // Step 2 — flush, so on-disk bytes match the live state.
        if !self.read_only {
            self.flush()?;
        }

        // Step 3 — stream from the open handle into a sibling temp.
        // Using the open handle (instead of a second open on `self.path`)
        // means a Windows mandatory lock can't block the copy.
        let parent = dest.parent().ok_or_else(|| {
            MnemoError::Invalid(format!(
                "export_encrypted: dest {} has no parent directory",
                dest.display()
            ))
        })?;
        // A new file under a fresh name: `create_new` refuses anything
        // already there, a symlink included, and a taken name gets another.
        let (tmp, mut out) = {
            let mut attempt = 0;
            loop {
                let tmp = temp_sibling(dest, "export");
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
        // Scope the temp handle so it closes before the rename on
        // Windows (which refuses to rename a file this process has open).
        {
            let src = self.pager.file_mut();
            src.seek(SeekFrom::Start(0))?;
            let mut buf = vec![0u8; 1 << 20]; // 1 MiB
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
            }
            out.sync_all()?;
            crate::bump_fsync();
            drop(out);
        }

        // Step 4 — atomic rename onto `dest`.
        if let Err(e) = std::fs::rename(&tmp, dest) {
            // Best-effort cleanup; propagate the rename error.
            let _ = std::fs::remove_file(&tmp);
            return Err(MnemoError::Io(e));
        }

        // Step 5 — fsync the parent directory on Unix so the rename
        // itself is durable. On Windows directory syncs aren't
        // supported; the rename above is atomic enough on NTFS.
        #[cfg(unix)]
        {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
                crate::bump_fsync();
            }
        }
        #[cfg(not(unix))]
        {
            let _ = parent;
        }

        Ok(())
    }

    /// Change the passphrase. Cheap: re-derives the KEK and re-wraps the DEK;
    /// the encrypted pages are never rewritten.
    ///
    /// **This changes the secret that opens this file from now on; anyone who
    /// had the file and the old secret can still read it and later writes.**
    /// The data key stays the same, so an earlier copy of the file (or of
    /// just its header) and the old passphrase still unlock it. The old wrap
    /// is scrubbed from this file (the previous WAL region is zeroed, and any
    /// stale copy of the old header's key wrap is overwritten); that's
    /// hygiene, not revocation. **To revoke, rotate:** rekey, then
    /// [`Mnemo::compact_file`] (`mnemo rekey --rotate`), which rewrites the
    /// file under a fresh data key. Rotation can't erase old ciphertext the storage hardware still holds: flash keeps rewritten blocks until it reuses them, and that's out of the engine's hands.
    ///
    /// **An error means the old secret is still in force,** for this handle
    /// and for the file, including after later writes and a close (REKEY-1).
    /// The one exception is when the new header's write fails and putting
    /// the old one back fails too: the error then says so, and the file may
    /// open with either secret.
    ///
    /// `Ok` means the new secret is in force. Scrubbing the old wrap
    /// afterwards is hygiene; if part of it fails, the rekey still succeeds
    /// and [`Mnemo::rekey_cleanup_error`] says what was left.
    pub fn rekey(&mut self, new_passphrase: &str, kdf: KdfParams) -> Result<()> {
        self.rekey_secret(new_passphrase.as_bytes(), SecretKind::Passphrase, kdf)
    }

    /// PERF-1 step 7: switch to (or rotate) a raw 256-bit key, recording
    /// [`KdfParams::raw_key`] in the header. Like [`Mnemo::rekey`], only the
    /// wrapped DEK changes; pages aren't rewritten, and it doesn't revoke
    /// the old key (see [`Mnemo::rekey`]).
    ///
    /// Errors and the cleanup report work as in [`Mnemo::rekey`].
    pub fn rekey_with_key(&mut self, new_key: &[u8; crypto::KEY_LEN]) -> Result<()> {
        self.rekey_secret(new_key, SecretKind::Key, KdfParams::raw_key())
    }

    pub(super) fn rekey_secret(
        &mut self,
        secret: &[u8],
        kind: SecretKind,
        kdf: KdfParams,
    ) -> Result<()> {
        if self.shared {
            // RB-007.2: the shared handle would keep the old secret, and
            // fail at the next compaction or recovery.
            return Err(MnemoError::Unsupported(
                "inside a shared-mode window, change the passphrase with SharedMnemo::rekey, \
                 which also updates the secret the handle keeps. Nothing was changed"
                    .into(),
            ));
        }
        self.rekey_unchecked(secret, kind, kdf, None)
    }

    /// 12.3 (the keys note, section 4): [`Mnemo::rekey`] or
    /// [`Mnemo::rekey_with_key`], with `before_commit` run once the new salt
    /// is drawn and before anything is written, so a caller can store the new
    /// secret under that salt first. An error from it stops the rekey with
    /// nothing changed. Used by [`crate::keys::rekey_stored`].
    pub(crate) fn rekey_staged(
        &mut self,
        secret: &[u8],
        kind: SecretKind,
        kdf: KdfParams,
        before_commit: &mut crypto::SaltHook<'_>,
    ) -> Result<()> {
        if self.shared {
            return Err(MnemoError::Unsupported(
                "a staged rekey runs on a plain handle only".into(),
            ));
        }
        self.rekey_unchecked(secret, kind, kdf, Some(before_commit))
    }

    /// The rekey itself; [`SharedMnemo::rekey`] calls it in its window. 12.3:
    /// where every rekey meets, so a passphrase with raw-key parameters is
    /// refused here (the keys note, section 1, rule 2).
    pub(super) fn rekey_unchecked(
        &mut self,
        secret: &[u8],
        kind: SecretKind,
        kdf: KdfParams,
        before_commit: Option<&mut crypto::SaltHook<'_>>,
    ) -> Result<()> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        crypto::check_kdf_for(kind, kdf)?;
        self.rekey_cleanup = None;
        self.flush()?;
        // v0.14.0 step 1: `flush` checks only when it has something to
        // write; the rekey writes either way.
        self.ensure_not_replaced()?;
        let new_salt = crypto::random_salt();
        let new_kek = crypto::derive_kek(secret, &new_salt, kdf)?;
        let new_nonce = crypto::random_nonce();
        let wrapped = crypto::wrap_dek(&new_kek, &new_nonce, self.pager.dek())?;
        if wrapped.len() != WRAPPED_DEK_LEN {
            return Err(MnemoError::Crypto("unexpected wrapped DEK length".into()));
        }
        let mut wrapped_dek = [0u8; WRAPPED_DEK_LEN];
        wrapped_dek.copy_from_slice(&wrapped);
        // 12.3: the caller stores the new secret under `new_salt` before
        // anything is written.
        if let Some(hook) = before_commit {
            hook(&new_salt)?;
        }

        // SEC-2: the old header's key wrap (salt, DEK nonce, wrapped DEK, as
        // laid out at header bytes 86..162), to scrub once the new header
        // is committed.
        let mut old_wrap =
            Vec::with_capacity(crypto::SALT_LEN + crypto::NONCE_LEN + WRAPPED_DEK_LEN);
        old_wrap.extend_from_slice(&self.header.salt);
        old_wrap.extend_from_slice(&self.header.dek_nonce);
        old_wrap.extend_from_slice(&self.header.wrapped_dek);

        // REKEY-1 (RB-004.2): until the new page 0 is on disk, a failure puts
        // these back, so an `Err` means "still the old secret".
        let before = self.header.clone();
        let before_kdf = self.kdf;

        self.header.salt = new_salt;
        self.header.dek_nonce = new_nonce;
        self.header.wrapped_dek = wrapped_dek;
        self.header.m_cost = kdf.m_cost;
        self.header.t_cost = kdf.t_cost;
        self.header.p_cost = kdf.p_cost;
        self.kdf = kdf;

        // DUR-1 (R-002.1): WAL-log the new page 0 before touching it.
        // Allocate a fresh WAL region at the tail so that a crash during
        // the rekey leaves either the old region (old passphrase works)
        // or the new region (new passphrase works) fully committed —
        // overwriting the existing region would risk destroying both.
        let old_wal_start = self.header.wal_start;
        let new_pages = self.header.wal_pages;
        let new_start = self.header.next_page;
        self.header.next_page += new_pages;
        self.header.wal_start = new_start;
        self.header.wal_pages = new_pages;
        self.header.wal_seq += 1;

        // The steps of `relocate_header_through_wal`, apart, so a failure
        // can be told from one before page 0 and one after it.
        self.header.write_counter = self.pager.write_counter;
        let mut page = self.header.to_page();
        if let Err(e) = self.header.apply_seal(&mut page, self.pager.dek()) {
            return Err(self.undo_rekey(before, before_kdf, None, false, e));
        }
        let frames = vec![(0u64, page.to_vec())];
        let txn_id = self.header.wal_seq;
        if let Err(e) = wal::commit(self.pager.file_mut(), new_start, new_pages, txn_id, &frames) {
            let region = Some((new_start, new_pages));
            return Err(self.undo_rekey(before, before_kdf, region, false, e));
        }
        if let Err(e) = self
            .pager
            .write_raw(0, &page)
            .and_then(|_| self.pager.sync())
        {
            let region = Some((new_start, new_pages));
            return Err(self.undo_rekey(before, before_kdf, region, true, e));
        }

        // The new page 0 is on disk: the new secret is in force, and nothing
        // below fails the rekey. SEC-2 (RB-001.30): zero the old region's
        // first frame header (so no scan reads it as a WAL), then all of it
        // (its frames hold page-0 images with the old wrap), then any other
        // stale copy of the old wrap in the file (an earlier, grown or
        // relocated region). Each step runs even if the one before failed.
        // Hygiene only: a copy of the file taken before the rekey still
        // opens with the old secret (see `rekey`).
        let mut left = Vec::new();
        if let Err(e) = wal::invalidate_region(self.pager.file_mut(), old_wal_start) {
            left.push(format!("clearing the old WAL region's first frame: {e}"));
        }
        if let Err(e) = wal::scrub_region(self.pager.file_mut(), old_wal_start, new_pages) {
            left.push(format!("zeroing the old WAL region: {e}"));
        }
        if let Err(e) = scrub_bytes(self.pager.file_mut(), &old_wrap) {
            left.push(format!("overwriting other copies of the old key wrap: {e}"));
        }
        self.rekey_cleanup = (!left.is_empty()).then(|| left.join("; "));
        // FMT-9 (a): the old region is freed by the next commit (see
        // `ensure_wal_capacity`).
        self.release_pages(old_wal_start, new_pages);
        Ok(())
    }

    /// REKEY-1: a rekey failed before its new page 0 was on disk. Put the
    /// header and the KDF back, so the handle (and every later write) uses
    /// the old secret. Then, best effort: zero the new WAL region, whose
    /// commit wraps the data key under the new secret, so a later
    /// torn-header scan can't find it; and, if page 0 may have been
    /// written, write the old one back.
    fn undo_rekey(
        &mut self,
        before: crate::format::Header,
        before_kdf: KdfParams,
        new_region: Option<(u64, u64)>,
        page0_written: bool,
        err: MnemoError,
    ) -> MnemoError {
        self.header = before;
        self.kdf = before_kdf;
        // RB-005.2: a failed zeroing is reported, not dropped. The old
        // secret is still in force either way; what's left is a committed
        // copy of the new key wrap in the region past the file's end,
        // which a torn-header scan could use with the new secret until a
        // compaction clears it (a later write over those pages also does).
        let scrub_failed = new_region.and_then(|(start, pages)| {
            wal::scrub_region(self.pager.file_mut(), start, pages).err()
        });
        let with_scrub_note = |err: MnemoError| match &scrub_failed {
            None => err,
            Some(e) => MnemoError::Io(std::io::Error::other(format!(
                "{err}; the old secret is still in force, but zeroing the new key wrap's \
                 copy failed ({e}), so a copy may be left in the file until `mnemo compact` \
                 clears it (a later write over those pages also does)"
            ))),
        };
        if !page0_written {
            return with_scrub_note(err);
        }
        self.header.write_counter = self.pager.write_counter;
        let mut page = self.header.to_page();
        let put_back = self
            .header
            .apply_seal(&mut page, self.pager.dek())
            .and_then(|_| self.pager.write_raw(0, &page))
            .and_then(|_| self.pager.sync());
        match put_back {
            Ok(()) => with_scrub_note(err),
            // `mnemo rekey` looks for "may open with either secret" to leave
            // out its "the passphrase was not changed": keep the phrase.
            Err(again) => MnemoError::Io(std::io::Error::other(format!(
                "rekey failed writing the new header ({err}), and the old header \
                 couldn't be written back ({again}): the file {EITHER_SECRET}; close it \
                 without writing and try both"
            ))),
        }
    }

    /// 12.3: whether `e` is REKEY-1's one exception, the error that says the
    /// file may open with either secret. Kept beside the message it reads.
    pub(crate) fn rekey_left_either_secret(e: &MnemoError) -> bool {
        e.to_string().contains(EITHER_SECRET)
    }

    /// REKEY-1 (RB-004.2): after a successful [`Mnemo::rekey`] or
    /// [`Mnemo::rekey_with_key`], what couldn't be scrubbed of the old key
    /// wrap, or `None` if it all was. The rekey took effect either way; what
    /// is left is plaintext key-wrap bytes the old secret could still use, so
    /// to be sure, rotate (`compact_file`) as [`Mnemo::rekey`] describes.
    /// Each rekey resets it.
    pub fn rekey_cleanup_error(&self) -> Option<&str> {
        self.rekey_cleanup.as_deref()
    }

    /// SEC-2 (RB-001.30): write a copy of this database at `dest` under a
    /// **fresh data key**, protected by `passphrase` through `kdf`. It goes
    /// through the compaction path (live memories, the result cache and
    /// the index, no history), so the copy shares no key material with
    /// this file: neither this file's passphrase nor its data key opens
    /// it, and its passphrase opens nothing here. This file is flushed
    /// first (unless read-only) and is otherwise unchanged; `dest` must not
    /// exist. The copy is v9.
    pub fn export_rekeyed(
        &mut self,
        dest: impl AsRef<Path>,
        passphrase: &str,
        kdf: KdfParams,
    ) -> Result<CompactReport> {
        self.export_rekeyed_secret(
            dest.as_ref(),
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            kdf,
        )
    }

    /// [`Mnemo::export_rekeyed`] protected by a raw 256-bit key (no KDF).
    pub fn export_rekeyed_with_key(
        &mut self,
        dest: impl AsRef<Path>,
        key: &[u8; crypto::KEY_LEN],
    ) -> Result<CompactReport> {
        self.export_rekeyed_secret(dest.as_ref(), key, SecretKind::Key, KdfParams::raw_key())
    }

    pub(super) fn export_rekeyed_secret(
        &mut self,
        dest: &Path,
        secret: &[u8],
        kind: SecretKind,
        kdf: KdfParams,
    ) -> Result<CompactReport> {
        crypto::check_kdf_for(kind, kdf)?;
        if paths_refer_to_same_file(&self.path, dest).unwrap_or(false) {
            return Err(MnemoError::Invalid(format!(
                "export_rekeyed refuses to overwrite the open database at {}",
                dest.display()
            )));
        }
        if dest.exists() {
            return Err(MnemoError::Invalid(format!(
                "{} already exists",
                dest.display()
            )));
        }
        if !self.read_only {
            self.flush()?;
        }
        let config = MnemoConfig {
            dimensions: self.dimensions,
            kdf,
            store_float_vectors: self.float_vectors(),
            ..Default::default()
        };
        let (tmp, mut new) = create_temp(dest, "export", secret, kind, config, None)?;
        let result = (|| {
            let report = self.copy_live_into(&mut new, CompactOptions::default())?;
            new.flush()?;
            drop(new);
            std::fs::rename(&tmp, dest)?;
            Ok(report)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// The compaction copy: every live, unexpired memory and cache entry of
    /// `self` into `new` (a freshly created file), and the index if `self`
    /// has one. Counts as [`CompactReport`].
    pub(super) fn copy_live_into(
        &mut self,
        new: &mut Mnemo,
        opts: CompactOptions,
    ) -> Result<CompactReport> {
        // FMT-9e: compaction rewrites everything, so it compresses every
        // thread turn, recent or not.
        new.turn_compress_after = 0;
        new.snapshot_retention = self.snapshot_retention;
        if opts.drop_turn_vectors {
            new.embed_turns = false;
        }
        // ANN-1.1: compaction is "re-tune for the current size" by
        // default. Pass IndexConfig::default() so partitions,
        // subspaces, n_probe and n_rerank are all re-derived from the
        // compacted vector count. Previously we froze the pre-compact
        // (n_probe, n_rerank), which left the new index on stale
        // numbers for the smaller post-compact corpus.
        let want_index = self.has_index();
        let now = memory::now_secs();
        let all = self.memories()?;
        let before = all.len();
        let mut after = 0;
        let mut zero_vector_manifests = 0;
        let mut zero_vector_memories = 0;
        let mut non_turns: Vec<Memory> = Vec::new();
        let mut turns_by_thread: std::collections::BTreeMap<String, Vec<Memory>> =
            std::collections::BTreeMap::new();
        for mut m in all {
            if m.is_expired(now) {
                continue;
            }
            // 13a (R-010.8): a message acked more than 30 days ago.
            if super::coordination::compact_drops(&m, now) {
                continue;
            }
            // A file from before the zero-vector rule (Phase 3 PR 10a) can
            // hold all-zero vectors. A legacy onboarding or manifest memory
            // gets the sentinel unit vector a current manifest has, so it
            // behaves like a new one; any other is carried unchanged.
            if embed::is_zero_vector(&m.vector) {
                if crud::is_onboarding(&m) || is_manifest(&m) {
                    m.vector = Memory::scaffold_manifest(self.dimensions).vector;
                    zero_vector_manifests += 1;
                } else {
                    zero_vector_memories += 1;
                }
            }
            if m.metadata.get(MNEMO_META_KIND).and_then(Value::as_str) == Some(MNEMO_META_KIND_TURN)
            {
                if let Some(tid) = m.metadata.get(MNEMO_META_THREAD).and_then(Value::as_str) {
                    turns_by_thread.entry(tid.to_string()).or_default().push(m);
                    continue;
                }
            }
            non_turns.push(m);
        }

        for m in non_turns {
            // The engine's own copy: `_mnemo.*` keys come through as they
            // are, and the write-time zero-vector check doesn't apply.
            new.put_existing(m)?;
            after += 1;
        }

        // v0.24.0 (`decision.turn-markers-fold`, `REV-027.3`): fold consecutive
        // marker-only turn records per thread during compaction, preserving
        // real-text turn embeddings untouched and recording absorbed turn IDs.
        let max_chunk_bytes = if new.is_v9() {
            V9_TURN_CHUNK_BYTES
        } else {
            THREAD_TURN_CHUNK_BYTES
        };
        let mut folded_marker_turns = 0usize;
        let mut dropped_turn_vectors = 0usize;
        for (_, mut turns) in turns_by_thread {
            turns.sort_by(|a, b| {
                let seq_a = a
                    .metadata
                    .get(MNEMO_META_SEQ)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let seq_b = b
                    .metadata
                    .get(MNEMO_META_SEQ)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let part_a = a
                    .metadata
                    .get(MNEMO_META_PART)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let part_b = b
                    .metadata
                    .get(MNEMO_META_PART)
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                seq_a
                    .cmp(&seq_b)
                    .then_with(|| part_a.cmp(&part_b))
                    .then_with(|| a.created_at.cmp(&b.created_at))
                    .then_with(|| a.id.cmp(&b.id))
            });
            let outcome = fold_thread_turns_for_compact(turns, max_chunk_bytes);
            folded_marker_turns += outcome.folded_count;
            for mut entry in outcome.turns {
                let prev_had_vec = !super::records::is_sentinel_f32(&entry.memory.vector)
                    && !embed::is_zero_vector(&entry.memory.vector);
                let drop_vec = opts.drop_turn_vectors && prev_had_vec;
                let write_vectorless = opts.drop_turn_vectors || !prev_had_vec;
                let vec_changes =
                    write_vectorless && !super::records::is_sentinel_f32(&entry.memory.vector);
                // RB-035.2: capture pre-drop `(old_pair, max_hlc)` BEFORE
                // replacing `entry.memory.vector`, then normalize the vector to
                // the sentinel unit vector BEFORE computing `version_hash` so
                // `sync_export` / `merge_files` see clean causal descent from
                // the embedded version with zero spurious conflicts.
                let lineage = match entry.modified {
                    Some((old_pair, max_hlc)) => Some((old_pair, max_hlc)),
                    None if vec_changes => {
                        let old_pair = super::merge::own_pair(&entry.memory);
                        let max_hlc = entry
                            .memory
                            .metadata
                            .get(MNEMO_META_HLC)
                            .and_then(Value::as_u64)
                            .unwrap_or((entry.memory.id.0 >> 80) as u64);
                        Some((old_pair, max_hlc))
                    }
                    None => None,
                };
                if write_vectorless {
                    entry.memory.vector = new.sentinel_vector();
                }
                if let Some((old_pair, max_hlc)) = lineage {
                    // RB-024.1 / RB-035.2: stamp modified or vector-dropped
                    // survivor turns cleanly so `sync_export` / `merge_files`
                    // see a strictly newer HLC descending from the pre-compact
                    // version rather than a tied HLC with a mismatched
                    // `_mnemo.ver`.
                    if !new.hlc_clock.older_build {
                        let updated_ms = entry
                            .memory
                            .metadata
                            .get(crate::memory::MNEMO_META_UPDATED_AT)
                            .and_then(Value::as_i64)
                            .map_or(0, |s| s.max(0) as u64 * 1000);
                        let hlc = new.next_hlc(max_hlc.max(updated_ms.saturating_sub(1)));
                        entry
                            .memory
                            .metadata
                            .insert(MNEMO_META_HLC.to_string(), Value::from(hlc));
                        let mut before_prev = super::records::hlc_prev(&entry.memory);
                        before_prev.insert(old_pair);
                        super::records::set_hlc_prev(&mut entry.memory, before_prev);
                        entry
                            .memory
                            .metadata
                            .entry(crate::memory::MNEMO_META_FIRST_HLC.to_string())
                            .or_insert_with(|| Value::from((entry.memory.id.0 >> 80) as u64));
                        entry
                            .memory
                            .metadata
                            .remove(crate::memory::MNEMO_META_MERGE_HEADS);
                        entry
                            .memory
                            .metadata
                            .remove(crate::memory::MNEMO_META_MERGE_STATUS_CONFLICT);
                        entry
                            .memory
                            .metadata
                            .remove(crate::memory::MNEMO_META_MERGE_STATUS_HEADS);
                        let ver = super::records::version_hash(&entry.memory);
                        entry
                            .memory
                            .metadata
                            .insert(MNEMO_META_VER.to_string(), Value::from(ver));
                    }
                }
                if write_vectorless {
                    if drop_vec {
                        dropped_turn_vectors += 1;
                    }
                    new.put_existing_vectorless(entry.memory)?;
                } else {
                    new.put_existing(entry.memory)?;
                }
                after += 1;
            }
            // RB-024.1: emit turn tombstones for every absorbed marker-only
            // turn so `merge_files` / `sync_import` delete them across peers
            // instead of resurrecting them alongside the folded survivor.
            for absorbed in outcome.absorbed {
                new.put_tombstone(&absorbed.id, Some(&absorbed))?;
            }
        }
        if want_index && after > 0 {
            new.build_index_with(IndexConfig::default())?;
        }

        // Count + copy cache entries. We walk `self.cache_dir` by index
        // so each hop reads the directory's live `accessed_at` /
        // `access_count` directly rather than going through
        // `cache_get` (which would also treat read-only semantics,
        // tombstones, etc. — we want the raw, authoritative values).
        let mut cache_before = 0usize;
        let mut cache_after = 0usize;
        let positions: Vec<usize> = (0..self.cache_dir.len()).collect();
        for pos in positions {
            let (keep, reserved, is_sync) = {
                let e = &self.cache_dir[pos];
                (
                    !e.deleted && !e.is_expired(now),
                    embed::is_reserved_namespace(&e.namespace),
                    e.namespace == crate::sync::state::SYNC_NAMESPACE,
                )
            };
            if keep {
                if is_sync {
                    // Handled below so `export_cursor` is reset for `new`'s fresh `wal_seq`.
                    continue;
                }
                // EMBED-ID-1: the engine's own entries (the embedder
                // identity) are copied but not counted.
                new.copy_cache_entry_from(self, pos)?;
                if !reserved {
                    cache_before += 1;
                    cache_after += 1;
                }
            }
        }
        // RB-022.2: `new` starts with `wal_seq == 1`, so a pre-compaction
        // `export_cursor` would sit ahead of `new`'s generations and skip
        // future in-place updates; reset `export_cursor` while keeping
        // `exported` / `imported` so unchanged records don't re-export.
        if let Some(mut sync) = self.read_sync_state()? {
            sync.export_cursor = 0;
            new.write_sync_state(&sync)?;
        }
        Ok(CompactReport {
            before,
            after,
            cache_before,
            cache_after,
            zero_vector_manifests,
            zero_vector_memories,
            folded_marker_turns,
            dropped_turn_vectors,
        })
    }

    /// Decrypt and validate every live record. Returns the count verified
    /// across memories **and** cache entries (FIX-1 R-001.1: now that the
    /// cache survives compaction, `verify()` has to walk it too — the
    /// pre-FIX-1 implementation only checked `self.catalog`, so a
    /// corrupted cache record went unnoticed).
    pub fn verify(&mut self) -> Result<usize> {
        Ok(self.verify_report()?.records)
    }

    /// [`Mnemo::verify`], also counting the memories whose vector is all
    /// zeros. A file written before the zero-vector rule (Phase 3 PR 10a)
    /// can hold them; they decode fine but score 0.0 on every vector query.
    /// `mnemo verify` warns about them, and compaction carries them
    /// (giving a legacy manifest the sentinel vector).
    pub fn verify_report(&mut self) -> Result<VerifyReport> {
        let entries: Vec<CatalogEntry> = self
            .catalog
            .iter()
            .filter(|e| !e.deleted)
            .cloned()
            .collect();
        let mut n = entries.len();
        let mut zero_vector_memories = 0;
        for e in &entries {
            let bytes = self.read_record(e)?;
            let m: Memory = self.decode_memory(&bytes)?;
            // FMT-9b / v0.33.0: and the row's vector column entry (vectorless
            // rows on v9 have `vec_page == 0` and no staged vector).
            let zero = if let Some(r) = e.v9 {
                if r.vec_page == 0 && !self.has_hot_vector(e) {
                    false
                } else {
                    let (h, _) = self.column_entry(e)?;
                    if h.len() != self.dimensions {
                        return Err(MnemoError::Invalid(
                            "vector entry has the wrong width".into(),
                        ));
                    }
                    // fp16 +0.0 and -0.0.
                    !h.is_empty() && h.iter().all(|b| b & 0x7fff == 0)
                }
            } else {
                embed::is_zero_vector(&m.vector)
            };
            if zero {
                zero_vector_memories += 1;
            }
        }

        // Also decode every live cache entry. Tombstoned entries are
        // skipped — their pages are orphan ciphertext awaiting
        // `compact_file`, same as deleted memories. Expired entries
        // are *still* on disk until compaction, so we verify them too.
        let cache_positions: Vec<(u64, u32, u32, u64, bool)> = self
            .cache_dir
            .iter()
            .filter(|e| !e.deleted)
            .map(|e| {
                let reserved = embed::is_reserved_namespace(&e.namespace);
                (e.start_page, e.page_count, e.len, e.gen, reserved)
            })
            .collect();
        for (start_page, page_count, len, gen, reserved) in cache_positions {
            let buf = self.read_record_run(start_page, page_count, len, gen)?;
            let _c: CacheEntry = rmp_serde::from_slice(&buf)
                .map_err(|err| MnemoError::Serialize(err.to_string()))?;
            // EMBED-ID-1: the engine's own entries are checked, not counted.
            if !reserved {
                n += 1;
            }
        }
        // FMT-9 (a): no free run may overlap a page the committed state
        // references (records, cache entries, control runs, the WAL).
        if self.is_v9() {
            self.check_free_list_disjoint()?;
        }
        Ok(VerifyReport {
            records: n,
            zero_vector_memories,
            keyword_tokenizer: self.keyword_tokenizer()?,
        })
    }

    /// RB-015.1 (v0.19.1): read the persisted ANN index run and its delta
    /// runs from disk, apart from [`Mnemo::verify_report`]'s records. The
    /// index is derived data, so a damaged one is reported, not an error:
    /// the memories are intact and `mnemo index --rebuild` replaces it. An
    /// I/O error still fails the call. Reads only; this handle's own
    /// loaded index (if any) isn't touched.
    pub fn verify_index(&mut self) -> Result<IndexCheck> {
        let h = &self.header;
        let (start, pages, len, gen, delta) = (
            h.index_start,
            h.index_pages,
            h.index_len,
            h.index_gen,
            h.index_delta,
        );
        if pages == 0 {
            return Ok(IndexCheck::None);
        }
        let damaged = |e: MnemoError| -> Result<IndexCheck> {
            if index_damage(&e) {
                Ok(IndexCheck::Damaged(e.to_string()))
            } else {
                Err(e)
            }
        };
        let buf = match read_run_bytes(&mut self.pager, start, pages, len, gen) {
            Ok(b) => b,
            Err(e) => return damaged(e),
        };
        let decoded: Result<crate::index::IvfPqIndex> = if !self.is_v9() {
            rmp_serde::from_slice(&buf).map_err(|e| MnemoError::Serialize(e.to_string()))
        } else {
            match buf.first() {
                Some(&V9_INDEX_LAYOUT) => {
                    crate::index::IvfPqIndex::read_layout2(&mut &buf[1..], buf.len() as u64 - 1)
                }
                Some(&V9_INDEX_LAYOUT_MSGPACK) => rmp_serde::from_slice(&buf[1..])
                    .map_err(|e| MnemoError::Serialize(e.to_string())),
                Some(&other) => return Ok(IndexCheck::UnknownLayout(other)),
                None => Err(MnemoError::Invalid("the index run is empty".into())),
            }
        };
        let mut idx = match decoded {
            Ok(i) => i,
            Err(e) => return damaged(e),
        };
        if idx.dims() != self.dimensions {
            return damaged(MnemoError::Invalid(
                "ANN index dimensionality does not match the database".into(),
            ));
        }
        let delta_runs = if self.is_v9() {
            match apply_index_chain(&mut self.pager, &mut idx, delta) {
                Ok((chain, _)) => chain.len(),
                Err(e) => return damaged(e),
            }
        } else {
            0
        };
        Ok(IndexCheck::Ok {
            vectors: idx.len(),
            delta_runs,
        })
    }

    /// FMT-9 (a): fail if the free list (or a pending free) overlaps any
    /// page the current state references.
    pub(super) fn check_free_list_disjoint(&self) -> Result<()> {
        let h = &self.header;
        let mut live: Vec<(u64, u64, &str)> = vec![
            (h.wal_start, h.wal_pages, "WAL region"),
            (h.catalog_start, h.catalog_pages, "catalog run"),
            (h.index_start, h.index_pages, "index run"),
            (h.manifest_start, h.manifest_pages, "manifest run"),
            (h.cache_start, h.cache_pages, "cache directory run"),
            (h.free.start, h.free.pages, "free-list run"),
            (h.keys.start, h.keys.pages, "key-slot run"),
        ];
        live.extend(
            self.catalog
                .iter()
                .filter(|e| !e.deleted)
                .map(|e| (e.start_page, e.page_count as u64, "record")),
        );
        live.extend(
            self.cache_dir
                .iter()
                .filter(|e| !e.deleted)
                .map(|e| (e.start_page, e.page_count as u64, "cache entry")),
        );
        live.extend(self.col.page_rows.keys().map(|&p| (p, 1, "vector page")));
        live.extend(
            self.delta_chain
                .iter()
                .map(|r| (r.start, r.pages, "catalog delta run")),
        );
        live.extend(
            self.index_chain
                .iter()
                .map(|r| (r.start, r.pages, "index delta run")),
        );
        live.push((
            self.header.bm25.start,
            self.header.bm25.pages,
            "BM25 manifest",
        ));
        live.extend(
            self.bm25
                .manifest
                .segments
                .iter()
                .map(|t| (t.0, t.1, "BM25 segment")),
        );
        for (p, c, what) in live {
            if c == 0 {
                continue;
            }
            if self.free.overlaps(p, c) {
                return Err(MnemoError::Invalid(format!(
                    "free list overlaps a live {what} at page {p} (+{c})"
                )));
            }
            if self
                .pending_free
                .iter()
                .any(|&(q, n)| q < p + c && p < q + n)
            {
                return Err(MnemoError::Invalid(format!(
                    "a pending free overlaps a live {what} at page {p} (+{c})"
                )));
            }
        }
        Ok(())
    }

    /// The statistics that need no record decrypts and no index load
    /// (v0.12.2, RB-002.3): counts, sizes, the format, whether an index
    /// exists, the recall mode and the bytes the vector column needs. The
    /// first [`Mnemo::stats`] on a handle decrypts every record (for its
    /// agent list) and loads a persisted index; this is what a phone app
    /// polling the recall mode should call.
    pub fn stats_summary(&self) -> StatsSummary {
        let deleted = self.catalog.iter().filter(|e| e.deleted).count();
        let v9 = self.is_v9();
        let column = if v9 {
            (self.scored_rows() * crate::veccol::entry_len(self.dimensions)) as u64
        } else {
            0
        };
        let recall_mode = if self.has_index() {
            RecallMode::Indexed
        } else if v9 && column <= self.vector_cache_budget as u64 {
            RecallMode::ExactResident
        } else {
            RecallMode::ExactPaged
        };
        let rp = self.restore_points();
        StatsSummary {
            memories: self.len(),
            deleted,
            dimensions: self.dimensions,
            file_bytes: self.header.next_page * PAGE_SIZE as u64,
            format_version: self.header.version,
            wal_pages: self.header.wal_pages,
            has_index: self.has_index(),
            recall_mode,
            vector_column_bytes: column,
            snapshots_retained: rp.retained,
            oldest_restorable_at: rp.oldest_at,
            snapshot_pinned_bytes: rp.pinned_bytes,
        }
    }

    /// Summary statistics for the open database. The first call on a
    /// handle decrypts every record (to list the agents) and loads a
    /// persisted index; [`Mnemo::stats_summary`] does neither.
    pub fn stats(&mut self) -> Result<Stats> {
        let deleted = self.catalog.iter().filter(|e| e.deleted).count();
        // FIX-1 R-001.8 part 2: build the agent set lazily on first
        // call per handle, then maintain in `put` / invalidate in
        // `delete`. Pre-FIX-1 every `stats()` call decrypted every
        // live memory (O(N) AES-GCM decrypts just to list a usually-
        // tiny set of distinct agent IDs). On a 1M-memory database
        // this was in the multi-second range on hardware AES.
        if self.agent_set.is_none() {
            let built: std::collections::BTreeSet<String> =
                self.memories()?.into_iter().map(|m| m.agent_id).collect();
            self.agent_set = Some(built);
        }
        let agents: Vec<String> = self
            .agent_set
            .as_ref()
            .expect("agent_set just filled above")
            .iter()
            .cloned()
            .collect();
        let file_bytes = self.header.next_page * PAGE_SIZE as u64;
        let recall_mode = self.recall_mode()?;
        let rp = self.restore_points();
        Ok(Stats {
            memories: self.len(),
            deleted,
            dimensions: self.dimensions,
            file_bytes,
            agents,
            encrypted: self.header.flags & FLAG_ENCRYPTED != 0,
            created_at: self.header.created_at,
            index: {
                self.ensure_ann()?;
                self.ann.as_ref().map(|a| a.info())
            },
            wal_pages: self.header.wal_pages,
            fsyncs_last_flush: self.fsyncs_last_flush,
            format_version: self.header.version,
            recall_mode,
            snapshots_retained: rp.retained,
            oldest_restorable_at: rp.oldest_at,
            snapshot_pinned_bytes: rp.pinned_bytes,
            keyword_tokenizer: self.keyword_tokenizer()?,
        })
    }

    /// Rewrite the file, dropping tombstoned and expired memories and
    /// reclaiming stale pages left by updates. Done out-of-place via a temp
    /// file and an atomic rename.
    ///
    /// FIX-1 R-001.1 + R-002.2 part 2: the result cache now survives
    /// compaction. Every live, non-expired directory entry is copied
    /// into the new file verbatim — `created_at`, `ttl_secs`,
    /// `cost_hint_ms`, `key_preview`, `size_bytes`, `content_type`,
    /// `vector` and `model` come from the record body; `accessed_at`
    /// and `access_count` come from the *directory* (the record body
    /// only holds the insert-time snapshot — the directory is the
    /// source of truth for the live counts, as of v5's recall trick).
    /// Tombstoned and TTL-expired entries are dropped. Pre-FIX-1
    /// compaction kept only the memory catalog and silently emptied
    /// the cache; the Planner's interim README caveat (c417d2e) called
    /// that out — this PR removes the surprise.
    ///
    /// The output is always v9, so this is also how a v4–v8 file is
    /// converted: the only read-write open that accepts one (the v8
    /// sunset, v0.13). It keeps every live memory.
    pub fn compact_file(path: &str, passphrase: &str) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            0,
            &crate::SharedOptions::default(),
            CompactOptions::default(),
        )
    }

    /// [`Mnemo::compact_file`] with [`CompactOptions`] (for example,
    /// [`CompactOptions::drop_turn_vectors`]).
    pub fn compact_file_with_options(
        path: &str,
        passphrase: &str,
        compact_opts: CompactOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            0,
            &crate::SharedOptions::default(),
            compact_opts,
        )
    }

    /// PERF-1 step 7: [`Mnemo::compact_file`] for a raw-key database.
    pub fn compact_file_with_key(path: &str, key: &[u8; crypto::KEY_LEN]) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            key,
            SecretKind::Key,
            0,
            &crate::SharedOptions::default(),
            CompactOptions::default(),
        )
    }

    /// [`Mnemo::compact_file_with_options`] for a raw-key database.
    pub fn compact_file_with_key_and_options(
        path: &str,
        key: &[u8; crypto::KEY_LEN],
        compact_opts: CompactOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            key,
            SecretKind::Key,
            0,
            &crate::SharedOptions::default(),
            compact_opts,
        )
    }

    /// [`Mnemo::compact_file`] with the lock layer's options: how long to
    /// wait for the file's lock (`opts.deadline`; `compact_file` waits 10 s),
    /// a cancel, and `allow_network_fs`. `mnemo compact --wait` uses it.
    pub fn compact_file_waiting(
        path: &str,
        passphrase: &str,
        opts: crate::SharedOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            0,
            &opts,
            CompactOptions::default(),
        )
    }

    /// [`Mnemo::compact_file_waiting`] with [`CompactOptions`].
    pub fn compact_file_waiting_with_options(
        path: &str,
        passphrase: &str,
        opts: crate::SharedOptions,
        compact_opts: CompactOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            0,
            &opts,
            compact_opts,
        )
    }

    /// [`Mnemo::compact_file_waiting`] for a raw-key database.
    pub fn compact_file_waiting_with_key(
        path: &str,
        key: &[u8; crypto::KEY_LEN],
        opts: crate::SharedOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(
            path,
            key,
            SecretKind::Key,
            0,
            &opts,
            CompactOptions::default(),
        )
    }

    /// [`Mnemo::compact_file_waiting_with_key`] with [`CompactOptions`].
    pub fn compact_file_waiting_with_key_and_options(
        path: &str,
        key: &[u8; crypto::KEY_LEN],
        opts: crate::SharedOptions,
        compact_opts: CompactOptions,
    ) -> Result<CompactReport> {
        Self::compact_file_secret(path, key, SecretKind::Key, 0, &opts, compact_opts)
    }

    pub(super) fn compact_file_secret(
        path: &str,
        secret: &[u8],
        kind: SecretKind,
        format_version: u16,
        opts: &crate::SharedOptions,
        compact_opts: CompactOptions,
    ) -> Result<CompactReport> {
        // RB-007.3: compact the file the path names, through any symlink,
        // and rename over that file, so a link stays a link and every path
        // to the brain names the new file.
        let real = std::fs::canonicalize(path)?;
        // The one read-write open that takes a v4–v8 file (the v8 sunset).
        // RB-007.4: through the lock layer, so shared handles' busy reads
        // can't keep it out, and a shared caller that times out reads
        // "compact" in the lock-info note.
        let old = Mnemo::open_exclusive_secret(&real, secret, "compact", opts, true)?;
        // RB-007.8 item 8: with the exclusive lock held no compaction of
        // this file is running, so temp files left by dead ones can go.
        remove_dead_compaction_temps(&real);
        let dims = old.dimensions;
        // 12.3 (the keys note, section 1, rule 6): never lower the
        // parameters, and raise a passphrase file that's below the floor.
        let kdf = if kind == SecretKind::Passphrase && old.kdf.below_passphrase_floor() {
            old.kdf.for_passphrase()
        } else {
            old.kdf
        };
        // 12.3 (the salt rule): the new file keeps the salt, so whatever
        // found the secret for the old file (a keychain entry) finds it.
        let salt = old.header.salt;
        let config = MnemoConfig {
            dimensions: dims,
            kdf,
            // FMT-9f: compaction writes v9 (upgrading a v8 file),
            // unless `compact_file_to` asked for v8. A v9 file that
            // keeps float vectors keeps them.
            format_version,
            store_float_vectors: old.float_vectors(),
            ..Default::default()
        };
        // v0.14.0 step 1: a new file under a name no other compaction shares.
        let (tmp, new) = create_temp(&real, "compact", secret, kind, config, Some(salt))?;
        // Created owner-only; it keeps the old file's mode.
        if let Err(e) = copy_mode(old.pager.file(), new.pager.file()) {
            drop(new);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        // `compact_into` releases the old file's lock only after the rename.
        let result = Self::compact_into(old, new, &real, &tmp, |old, new| {
            old.copy_live_into(new, compact_opts)
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Write the compacted copy of `old` to `tmp`, then rename it over
    /// `path`, all while `old` holds the old file's exclusive lock.
    ///
    /// v0.14.0 step 1 (12.4's design note, "Gaps in today's code"): the lock
    /// used to be released before the rename. A process that opened the
    /// path in that window locked the old file and wrote to it, and the
    /// rename then replaced it, losing those writes. Holding the lock
    /// through the rename and the directory sync means a process either
    /// waits on the old file's lock (and then finds, by `open_with_lock`'s
    /// identity check, that the path names the new file) or opens the new
    /// file.
    ///
    /// **Windows and the toolchain.** Renaming over a file another handle
    /// holds open and locked works on Linux and macOS with every toolchain,
    /// and on Windows when the engine is built with Rust 1.85 or later,
    /// whose `std::fs::rename` uses POSIX semantics. Built with 1.75 to 1.84
    /// (the MSRV is 1.75), Windows refuses it with "Access is denied" (os
    /// error 5) while the old file is open, so the rename is retried once
    /// after the old handle is closed, as before v0.14.0. That leaves the
    /// old window open for those builds; each commit's identity check
    /// (`ensure_not_replaced`) then turns nearly every write that would have
    /// been lost into `Replaced`. (Probed on CI, 2026-11-13: 1.75 to 1.84
    /// refuse, 1.85 to 1.100 succeed; the released binaries are built with
    /// stable.)
    fn compact_into<R>(
        mut old: Mnemo,
        mut new: Mnemo,
        path: &Path,
        tmp: &Path,
        copy: impl FnOnce(&mut Mnemo, &mut Mnemo) -> Result<R>,
    ) -> Result<R> {
        let report = copy(&mut old, &mut new)?;

        new.flush()?;
        // The new file is closed before the rename: Windows won't rename a
        // file this process still has open.
        drop(new);

        match std::fs::rename(tmp, path) {
            Ok(()) => {}
            #[cfg(windows)]
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                // A toolchain before 1.85: see above.
                drop(old);
                std::fs::rename(tmp, path)?;
                return Ok(report);
            }
            Err(e) => return Err(MnemoError::Io(e)),
        }
        // Make the rename durable before the old file's lock goes.
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
                crate::bump_fsync();
            }
        }
        // Only now does the old file's lock go.
        drop(old);
        Ok(report)
    }

    /// 12.3 step 4 (v0.15): **embed every live memory again with
    /// `embedder`** and record its identity, so a file moves to a new model
    /// (or a new query convention, or a new width) in one step.
    ///
    /// It's a compaction with new vectors: it runs under the file's
    /// exclusive lock (waiting 10 s for it, like [`Mnemo::compact_file`]),
    /// writes a temp file beside the brain with the same salt and KDF
    /// parameters, and renames it over the brain while the lock is held. An
    /// interrupted run leaves the old file whole (and a temp file the next
    /// compaction or reembed removes), so the file never opens with two
    /// identities or mixed vectors.
    ///
    /// - Every live memory is embedded with [`Embedder::embed`] (the
    ///   document side), in batches of 64: facts, superseded versions (so
    ///   history reads stay consistent), essence items and thread turns.
    ///   A manifest and a thread link (`_mnemo.kind = "thread_link"`) keep
    ///   their sentinel vector, at the new width, and aren't embedded.
    /// - The new identity is recorded in the `_mnemo.embedder` entry and in
    ///   the manifest's `metadata.embedder`.
    /// - The result cache is copied as compaction copies it; a semantic
    ///   entry whose vector has the old width is dropped.
    /// - The ANN index is rebuilt if there was one, and the keyword index
    ///   with the current tokenizer (TOK-1). Snapshot history is dropped,
    ///   as by compaction.
    pub fn reembed_file(
        path: &str,
        passphrase: &str,
        embedder: &dyn Embedder,
    ) -> Result<ReembedReport> {
        Self::reembed_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            embedder,
            &crate::SharedOptions::default(),
        )
    }

    /// [`Mnemo::reembed_file`] for a raw-key database.
    pub fn reembed_file_with_key(
        path: &str,
        key: &[u8; crypto::KEY_LEN],
        embedder: &dyn Embedder,
    ) -> Result<ReembedReport> {
        Self::reembed_file_secret(
            path,
            key,
            SecretKind::Key,
            embedder,
            &crate::SharedOptions::default(),
        )
    }

    /// [`Mnemo::reembed_file`] with the lock layer's options (how long to
    /// wait for the lock, a cancel), as [`Mnemo::compact_file_waiting`].
    pub fn reembed_file_waiting(
        path: &str,
        passphrase: &str,
        embedder: &dyn Embedder,
        opts: crate::SharedOptions,
    ) -> Result<ReembedReport> {
        Self::reembed_file_secret(
            path,
            passphrase.as_bytes(),
            SecretKind::Passphrase,
            embedder,
            &opts,
        )
    }

    /// [`Mnemo::reembed_file_waiting`] for a raw-key database.
    pub fn reembed_file_waiting_with_key(
        path: &str,
        key: &[u8; crypto::KEY_LEN],
        embedder: &dyn Embedder,
        opts: crate::SharedOptions,
    ) -> Result<ReembedReport> {
        Self::reembed_file_secret(path, key, SecretKind::Key, embedder, &opts)
    }

    fn reembed_file_secret(
        path: &str,
        secret: &[u8],
        kind: SecretKind,
        embedder: &dyn Embedder,
        opts: &crate::SharedOptions,
    ) -> Result<ReembedReport> {
        let to = embedder.identity();
        if to.dimensions == 0 {
            return Err(MnemoError::Invalid(
                "reembed: the embedder's identity has 0 dimensions".into(),
            ));
        }
        let real = std::fs::canonicalize(path)?;
        let mut old = Mnemo::open_exclusive_secret(&real, secret, "reembed", opts, true)?;
        remove_dead_temps(&real, "reembed");
        let from = old.recorded_identity()?;
        let kdf = if kind == SecretKind::Passphrase && old.kdf.below_passphrase_floor() {
            old.kdf.for_passphrase()
        } else {
            old.kdf
        };
        let salt = old.header.salt;
        let config = MnemoConfig {
            dimensions: to.dimensions,
            kdf,
            format_version: 0,
            store_float_vectors: old.float_vectors(),
            ..Default::default()
        };
        let (tmp, new) = create_temp(&real, "reembed", secret, kind, config, Some(salt))?;
        if let Err(e) = copy_mode(old.pager.file(), new.pager.file()) {
            drop(new);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        let result = Self::compact_into(old, new, &real, &tmp, |old, new| {
            old.copy_reembedded_into(new, embedder, from.clone(), to.clone())
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// [`Mnemo::reembed_file`]'s copy: every live memory with a new vector,
    /// the new identity, and the cache.
    fn copy_reembedded_into(
        &mut self,
        new: &mut Mnemo,
        embedder: &dyn Embedder,
        from: Option<embed::EmbedderIdentity>,
        to: embed::EmbedderIdentity,
    ) -> Result<ReembedReport> {
        const BATCH: usize = 64;
        new.turn_compress_after = 0;
        let want_index = self.has_index();
        let now = memory::now_secs();
        let dims = to.dimensions;
        let mut live: Vec<Memory> = self
            .memories()?
            .into_iter()
            .filter(|m| !m.is_expired(now))
            .collect();
        let mut manifests = 0;
        let mut thread_links = 0;
        for m in live.iter_mut() {
            if embed::read_identity_from_metadata(&m.metadata).is_some() {
                embed::write_identity_into_metadata(&mut m.metadata, &to);
            }
        }
        // R-008.3: a manifest and a thread link carry a sentinel vector, not
        // an embedding of their text.
        let is_link = |m: &Memory| {
            matches!(
                m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str()),
                Some(
                    MNEMO_META_KIND_THREAD_LINK
                        | MNEMO_META_KIND_COMMIT_EVENT
                        | crate::policy::MNEMO_META_KIND_POLICY
                        | super::links::MNEMO_META_KIND_CANONICAL_LINK,
                )
            )
        };
        let to_embed: Vec<usize> = (0..live.len())
            .filter(|&i| !is_manifest(&live[i]) && !is_link(&live[i]))
            .collect();
        for chunk in to_embed.chunks(BATCH) {
            let texts: Vec<&str> = chunk.iter().map(|&i| live[i].content.as_str()).collect();
            let vectors = embedder.embed(&texts)?;
            if vectors.len() != texts.len() {
                return Err(MnemoError::Invalid(format!(
                    "reembed: the embedder returned {} vectors for {} texts",
                    vectors.len(),
                    texts.len()
                )));
            }
            for (&i, v) in chunk.iter().zip(vectors) {
                if v.len() != dims {
                    return Err(MnemoError::DimensionMismatch {
                        expected: dims,
                        got: v.len(),
                    });
                }
                if embed::is_zero_vector(&v) {
                    return Err(MnemoError::Invalid(format!(
                        "reembed: the embedder returned an all-zero vector for memory {}",
                        live[i].id
                    )));
                }
                live[i].vector = v;
            }
        }
        let memories = live.len();
        for mut m in live {
            if is_manifest(&m) {
                m.vector = Memory::scaffold_manifest(dims).vector;
                manifests += 1;
            } else if is_link(&m) {
                m.vector = new.sentinel_vector();
                thread_links += 1;
            }
            new.put_existing(m)?;
        }
        if want_index && memories > 0 {
            new.build_index_with(IndexConfig::default())?;
        }
        let mut cache_entries = 0;
        let mut cache_dropped = 0;
        for pos in 0..self.cache_dir.len() {
            let (keep, reserved, wrong_width) = {
                let e = &self.cache_dir[pos];
                (
                    !e.deleted && !e.is_expired(now),
                    embed::is_reserved_namespace(&e.namespace),
                    e.vector.as_ref().is_some_and(|v| v.len() != dims),
                )
            };
            if !keep
                || (reserved
                    && (self.cache_dir[pos].namespace == embed::IDENTITY_NAMESPACE
                        || self.cache_dir[pos].namespace == crate::sync::state::SYNC_NAMESPACE))
            {
                continue;
            }
            if wrong_width {
                cache_dropped += 1;
                continue;
            }
            new.copy_cache_entry_from(self, pos)?;
            if !reserved {
                cache_entries += 1;
            }
        }
        // RB-022.2: `new` starts with `wal_seq == 1` and every record's vector
        // was re-embedded (without changing `version_hash`), so reset
        // `export_cursor` and clear `exported`/`imported` so new vectors export.
        if let Some(mut sync) = self.read_sync_state()? {
            sync.export_cursor = 0;
            sync.exported.clear();
            sync.imported.clear();
            new.write_sync_state(&sync)?;
        }
        new.record_identity(&to)?;
        Ok(ReembedReport {
            memories: memories - manifests - thread_links,
            manifests,
            thread_links,
            cache_entries,
            cache_dropped,
            from,
            to,
        })
    }

    /// Copy one live cache entry from `old` at directory position
    /// `pos` into `self` (a freshly-created compaction target).
    /// Decrypts the old record body, substitutes the old *directory*'s
    /// `accessed_at` + `access_count` (the record body's copies are
    /// stale as of v5's directory-only hit path), re-encodes, writes
    /// a fresh record run, and pushes a matching directory entry.
    ///
    /// Caller is expected to have already filtered out tombstoned /
    /// expired entries and to call this on a read-write handle.
    pub(crate) fn copy_cache_entry_from(&mut self, old: &mut Mnemo, pos: usize) -> Result<()> {
        if self.read_only {
            return Err(MnemoError::ReadOnly);
        }
        // Snapshot the directory fields we need, so the borrow on
        // `old.cache_dir` ends before we touch `old.pager`.
        let (start_page, page_count, len, dir_accessed_at, dir_access_count, old_gen) = {
            let e = &old.cache_dir[pos];
            (
                e.start_page,
                e.page_count,
                e.len,
                e.accessed_at,
                e.access_count,
                e.gen,
            )
        };

        // Read + decrypt the old record body.
        let buf = old.read_record_run(start_page, page_count, len, old_gen)?;
        let mut entry: CacheEntry =
            rmp_serde::from_slice(&buf).map_err(|e| MnemoError::Serialize(e.to_string()))?;

        // Overwrite the stale body copies with the directory's live
        // values before persisting. Everything else — `created_at`,
        // `ttl_secs`, `cost_hint_ms`, `key_preview`, `size_bytes`,
        // `content_type`, `value`, `vector`, `model` — stays as the
        // body already recorded it.
        entry.accessed_at = dir_accessed_at;
        entry.access_count = dir_access_count;

        let bytes =
            rmp_serde::to_vec(&entry).map_err(|err| MnemoError::Serialize(err.to_string()))?;
        let (new_start_page, new_page_count, gen) = self.write_record(&bytes)?;

        let dir_entry = CacheDirectoryEntry {
            namespace: entry.namespace.clone(),
            key_hash: entry.key_hash,
            start_page: new_start_page,
            page_count: new_page_count,
            len: bytes.len() as u32,
            deleted: false,
            accessed_at: dir_accessed_at,
            access_count: dir_access_count,
            size_bytes: entry.size_bytes,
            ttl_secs: entry.ttl_secs,
            created_at: entry.created_at,
            vector: entry.vector.clone(),
            model: entry.model.clone(),
            gen,
        };
        let new_pos = self.cache_dir.len();
        self.cache_idx
            .insert(&entry.namespace, entry.key_hash, new_pos);
        self.cache_dir.push(dir_entry);
        self.dirty_cache = true;
        Ok(())
    }
}

/// SEC-2 (RB-001.30): overwrite every occurrence of `needle` in the file
/// with zeros, then sync. Rekey uses it for stale copies of the old header's
/// key wrap: they're plaintext (page 0 is sealed, not encrypted) and can sit
/// in WAL regions that were grown, relocated or freed. Every other page is
/// AES-GCM ciphertext, where a 76-byte random match doesn't happen.
pub(super) fn scrub_bytes(file: &mut std::fs::File, needle: &[u8]) -> Result<usize> {
    if needle.is_empty() {
        return Ok(0);
    }
    let len = file.seek(SeekFrom::End(0))?;
    let chunk = 1 << 20;
    let overlap = needle.len() - 1;
    let mut hits: Vec<u64> = Vec::new();
    let mut buf = vec![0u8; chunk + overlap];
    let mut pos: u64 = 0;
    while pos < len {
        let want = (chunk as u64 + overlap as u64).min(len - pos) as usize;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..want])?;
        let mut i = 0;
        while i + needle.len() <= want {
            if buf[i..i + needle.len()] == *needle {
                hits.push(pos + i as u64);
                i += needle.len();
            } else {
                i += 1;
            }
        }
        pos += chunk as u64;
    }
    hits.dedup();
    let zeros = vec![0u8; needle.len()];
    for off in &hits {
        file.seek(SeekFrom::Start(*off))?;
        file.write_all(&zeros)?;
    }
    if !hits.is_empty() {
        file.sync_all()?;
        crate::bump_fsync();
    }
    Ok(hits.len())
}

/// RB-007.8 item 8: remove the temp files that compactions of `brain` left
/// when their process died: in `brain`'s directory, regular files named
/// exactly `<brain's name>.compact-<pid>-<n>-<8 hex digits>.tmp` (the
/// pattern [`temp_sibling`] makes) whose pid isn't this process and no
/// longer runs, and, on Unix, that this user owns: in a shared directory
/// another user's file of the same name is left alone. Nothing else is
/// touched. Best effort; returns how many went.
///
/// Call it only with `brain`'s exclusive lock held: a live compaction holds
/// that lock for as long as its temp file exists. Off Unix no process
/// check is available, so nothing is removed.
pub(crate) fn remove_dead_compaction_temps(brain: &Path) -> usize {
    remove_dead_temps(brain, "compact")
}

/// [`remove_dead_compaction_temps`] for the temps of another operation
/// (`what`, as [`temp_sibling`] names them): 12.3's `init` uses "init".
pub(crate) fn remove_dead_temps(brain: &Path, what: &str) -> usize {
    let (Some(dir), Some(name)) = (brain.parent(), brain.file_name()) else {
        return 0;
    };
    let prefix = format!("{}.{what}-", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid) = file_name.to_str().and_then(|n| dead_temp_pid(n, &prefix)) else {
            continue;
        };
        if pid == std::process::id() || crate::shared::pid_alive(pid) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || !owned_by_us(&meta) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Whether this process's user owns the file (Unix). Elsewhere, true: the
/// caller removes nothing off Unix anyway.
#[cfg(unix)]
fn owned_by_us(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    #[cfg(any(test, feature = "failpoints"))]
    if let Some(uid) = crate::__failpoints::euid_override() {
        return meta.uid() == uid;
    }
    meta.uid() == rustix::process::geteuid().as_raw()
}

#[cfg(not(unix))]
fn owned_by_us(_meta: &std::fs::Metadata) -> bool {
    true
}

/// The pid in a compaction temp name `<prefix><pid>-<n>-<8 hex>.tmp`, if the
/// name is exactly that.
fn dead_temp_pid(name: &str, prefix: &str) -> Option<u32> {
    let rest = name.strip_prefix(prefix)?.strip_suffix(".tmp")?;
    let mut parts = rest.split('-');
    let (pid, n, nanos) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let hex8 = nanos.len() == 8 && nanos.bytes().all(|b| b.is_ascii_hexdigit());
    if parts.next().is_some() || !digits(pid) || !digits(n) || !hex8 {
        return None;
    }
    pid.parse().ok()
}

/// v0.24.0 (`decision.turn-markers-fold`, `REV-027.3`): fold consecutive
/// marker-only thread turn records during compaction.
///
/// - Consecutive marker-only turns following a real-text turn are summarized
///   into a single bounded `[folded N tool steps: …]` line (`<= 512` bytes)
///   appended to that preceding real-text turn (merging cleanly with any
///   existing trailing folded line on it), keeping its original embedding
///   untouched and recording all absorbed turn IDs in `_mnemo.folded_turn_ids`.
/// - A leading run of 2+ marker-only turns (or one whose preceding turn is
///   truncated or too close to `max_chunk_bytes`) is collapsed into 1
///   standalone folded marker-only record. A single standalone leading
///   marker-only turn is kept unchanged so compaction is idempotent.
///
struct FoldedTurnEntry {
    memory: Memory,
    /// Pre-fold `(hlc, ver)` pair and max HLC across survivor and absorbed
    /// turns whenever compaction mutated this survivor (`None` if untouched).
    modified: Option<((u64, u64), u64)>,
}

struct CompactFoldOutcome {
    turns: Vec<FoldedTurnEntry>,
    absorbed: Vec<Memory>,
    folded_count: usize,
}

/// Returns surviving turns (with CRDT pre-fold metadata when modified),
/// absorbed marker-only turns that need tombstones, and the absorbed count.
fn fold_thread_turns_for_compact(turns: Vec<Memory>, max_chunk_bytes: usize) -> CompactFoldOutcome {
    fn is_marker_turn_record(m: &Memory) -> bool {
        if m.metadata.contains_key(MNEMO_META_SHA256) || m.metadata.contains_key(MNEMO_META_PART) {
            return false;
        }
        m.metadata.get(MNEMO_META_MARKERS_ONLY) == Some(&Value::Bool(true))
            || crate::transcript::is_marker_only(&m.content)
    }

    fn collect_turn_ids(m: &Memory, out: &mut Vec<String>) {
        if let Some(tid) = m.metadata.get(MNEMO_META_TURN_ID).and_then(Value::as_str) {
            if !tid.is_empty() && !out.iter().any(|x| x == tid) {
                out.push(tid.to_string());
            }
        }
        if let Some(arr) = m
            .metadata
            .get(MNEMO_META_FOLDED_TURN_IDS)
            .and_then(Value::as_array)
        {
            for v in arr {
                if let Some(tid) = v.as_str() {
                    if !tid.is_empty() && !out.iter().any(|x| x == tid) {
                        out.push(tid.to_string());
                    }
                }
            }
        }
    }

    fn set_folded_turn_ids(m: &mut Memory, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        m.metadata.insert(
            MNEMO_META_FOLDED_TURN_IDS.into(),
            Value::Array(ids.into_iter().map(Value::String).collect()),
        );
    }

    fn split_trailing_folded_line(content: &str) -> (&str, Option<&str>) {
        if let Some((head, tail)) = content.rsplit_once('\n') {
            let trimmed = tail.trim();
            if trimmed.starts_with("[folded ")
                && trimmed.ends_with(']')
                && trimmed.contains(" tool step")
            {
                return (head, Some(trimmed));
            }
        }
        (content, None)
    }

    fn known_turn_ids(m: &Memory) -> Vec<String> {
        let mut known = Vec::new();
        collect_turn_ids(m, &mut known);
        known
    }

    fn existing_folded_ids(m: &Memory) -> Vec<String> {
        let mut ids = Vec::new();
        if let Some(arr) = m
            .metadata
            .get(MNEMO_META_FOLDED_TURN_IDS)
            .and_then(Value::as_array)
        {
            for v in arr {
                if let Some(tid) = v.as_str() {
                    if !tid.is_empty() && !ids.iter().any(|x| x == tid) {
                        ids.push(tid.to_string());
                    }
                }
            }
        }
        ids
    }

    fn flush_run(
        out: &mut Vec<FoldedTurnEntry>,
        run: &mut Vec<Memory>,
        absorbed_out: &mut Vec<Memory>,
        max_chunk_bytes: usize,
        folded_count: &mut usize,
    ) {
        if run.is_empty() {
            return;
        }
        if let Some(last_entry) = out.last_mut() {
            let last = &mut last_entry.memory;
            if !is_marker_turn_record(last) && !last.metadata.contains_key(MNEMO_META_SHA256) {
                let mut known = known_turn_ids(last);
                let (base, existing_folded) = split_trailing_folded_line(&last.content);
                let mut pieces: Vec<&str> = Vec::with_capacity(run.len() + 1);
                if let Some(prev) = existing_folded {
                    pieces.push(prev);
                }
                let mut has_new_piece = false;
                for m in run.iter() {
                    let tid = m.metadata.get(MNEMO_META_TURN_ID).and_then(Value::as_str);
                    let already_folded =
                        tid.is_some_and(|t| !t.is_empty() && known.iter().any(|k| k == t));
                    if !already_folded {
                        pieces.push(m.content.as_str());
                        has_new_piece = true;
                        collect_turn_ids(m, &mut known);
                    }
                }
                let next_content = if has_new_piece {
                    let summary = crate::transcript::format_folded_marker_summary(&pieces);
                    if base.len() + 1 + summary.len() > max_chunk_bytes {
                        None
                    } else {
                        let mut new_content = String::with_capacity(base.len() + 1 + summary.len());
                        new_content.push_str(base);
                        new_content.push('\n');
                        new_content.push_str(&summary);
                        Some(Some(new_content))
                    }
                } else {
                    // All turns in `run` were already folded into `last`: absorb
                    // and tombstone them without double-counting their steps.
                    Some(None)
                };
                if let Some(maybe_content) = next_content {
                    let pre_pair = super::merge::own_pair(last);
                    let mut max_hlc = pre_pair.0;
                    let mut ids = existing_folded_ids(last);
                    let orig_ids_len = ids.len();
                    let absorbed = run.len();
                    for m in run.drain(..) {
                        max_hlc = max_hlc.max(super::merge::own_pair(&m).0);
                        collect_turn_ids(&m, &mut ids);
                        absorbed_out.push(m);
                    }
                    let mut changed = false;
                    if let Some(new_content) = maybe_content {
                        if last.content != new_content {
                            last.content = new_content;
                            changed = true;
                        }
                    }
                    if ids.len() != orig_ids_len {
                        set_folded_turn_ids(last, ids);
                        changed = true;
                    }
                    if changed {
                        last_entry.modified = match last_entry.modified {
                            Some((orig_pair, orig_max)) => Some((orig_pair, orig_max.max(max_hlc))),
                            None => Some((pre_pair, max_hlc)),
                        };
                    }
                    *folded_count += absorbed;
                    return;
                }
            }
        }

        if run.len() == 1 {
            out.push(FoldedTurnEntry {
                memory: run.remove(0),
                modified: None,
            });
            return;
        }

        let mut iter = run.drain(..);
        let mut first = iter.next().expect("non-empty run");
        let pre_pair = super::merge::own_pair(&first);
        let mut max_hlc = pre_pair.0;
        let mut known = known_turn_ids(&first);
        let mut ids = existing_folded_ids(&first);
        let orig_ids_len = ids.len();

        let rest: Vec<Memory> = iter.collect();
        let mut pieces: Vec<&str> = Vec::with_capacity(rest.len() + 1);
        pieces.push(first.content.as_str());
        let mut has_new_piece = false;
        for m in &rest {
            let tid = m.metadata.get(MNEMO_META_TURN_ID).and_then(Value::as_str);
            let already_folded = tid.is_some_and(|t| !t.is_empty() && known.iter().any(|k| k == t));
            if !already_folded {
                pieces.push(m.content.as_str());
                has_new_piece = true;
                collect_turn_ids(m, &mut known);
            }
        }
        let summary = if has_new_piece {
            Some(crate::transcript::format_folded_marker_summary(&pieces))
        } else {
            None
        };

        let absorbed = rest.len();
        for m in rest {
            max_hlc = max_hlc.max(super::merge::own_pair(&m).0);
            collect_turn_ids(&m, &mut ids);
            absorbed_out.push(m);
        }
        let mut changed = false;
        if let Some(summary) = summary {
            if first.content != summary {
                first.content = summary;
                changed = true;
            }
        }
        if first.metadata.get(MNEMO_META_MARKERS_ONLY) != Some(&Value::Bool(true)) {
            first
                .metadata
                .insert(MNEMO_META_MARKERS_ONLY.into(), Value::Bool(true));
            changed = true;
        }
        if ids.len() != orig_ids_len {
            set_folded_turn_ids(&mut first, ids);
            changed = true;
        }
        out.push(FoldedTurnEntry {
            memory: first,
            modified: changed.then_some((pre_pair, max_hlc)),
        });
        *folded_count += absorbed;
    }

    let mut out = Vec::with_capacity(turns.len());
    let mut run: Vec<Memory> = Vec::new();
    let mut absorbed: Vec<Memory> = Vec::new();
    let mut folded_count = 0usize;

    for m in turns {
        if is_marker_turn_record(&m) {
            run.push(m);
        } else {
            flush_run(
                &mut out,
                &mut run,
                &mut absorbed,
                max_chunk_bytes,
                &mut folded_count,
            );
            out.push(FoldedTurnEntry {
                memory: m,
                modified: None,
            });
        }
    }
    flush_run(
        &mut out,
        &mut run,
        &mut absorbed,
        max_chunk_bytes,
        &mut folded_count,
    );
    CompactFoldOutcome {
        turns: out,
        absorbed,
        folded_count,
    }
}

/// The phrase REKEY-1's one exception carries; `mnemo rekey` and
/// [`crate::keys::rekey_stored`] look for it.
const EITHER_SECRET: &str = "may open with either secret";

/// A new, locked temp file next to `dest` (`Create::New`, so nothing already
/// at the name, a symlink included, is ever written through), under a fresh
/// name for each attempt while names are taken. RB-006.10.
pub(crate) fn create_temp(
    dest: &Path,
    what: &str,
    secret: &[u8],
    kind: SecretKind,
    config: MnemoConfig,
    salt: Option<[u8; crypto::SALT_LEN]>,
) -> Result<(PathBuf, Mnemo)> {
    let mut attempt = 0;
    loop {
        let tmp = temp_sibling(dest, what);
        match Mnemo::create_secret_new(&tmp, secret, kind, config, salt) {
            Ok(new) => return Ok((tmp, new)),
            Err(e) if is_name_taken(&e) && attempt + 1 < TEMP_NAME_ATTEMPTS => attempt += 1,
            Err(e) => {
                // v0.21.0: a create that failed after making the file (a
                // write error) leaves nothing; a taken name isn't ours.
                if !is_name_taken(&e) {
                    let _ = std::fs::remove_file(&tmp);
                }
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_turn(turn_id: &str, content: &str, markers_only: bool, folded: &[&str]) -> Memory {
        let mut m = Memory::new(content, MemoryType::Episodic, vec![1.0, 0.0, 0.0, 0.0]);
        m.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_TURN.into()),
        );
        m.metadata
            .insert(MNEMO_META_THREAD.into(), Value::String("t".into()));
        m.metadata
            .insert(MNEMO_META_TURN_ID.into(), Value::String(turn_id.into()));
        if markers_only {
            m.metadata
                .insert(MNEMO_META_MARKERS_ONLY.into(), Value::Bool(true));
        }
        if !folded.is_empty() {
            m.metadata.insert(
                MNEMO_META_FOLDED_TURN_IDS.into(),
                Value::Array(folded.iter().map(|s| Value::String((*s).into())).collect()),
            );
        }
        m
    }

    #[test]
    fn rb024_1_repeat_fold_skips_already_folded_and_own_turn_ids() {
        // Real-text survivor already folded t1 & t2; t1, t0 (own id), and a new t3 arrive.
        let survivor = mk_turn(
            "t0",
            "Inspect auth\n[folded 2 tool steps: read_file x2]",
            false,
            &["t1", "t2"],
        );
        let dup_t1 = mk_turn("t1", "[tool_use name=read_file]", true, &[]);
        let dup_own = mk_turn("t0", "[tool_use name=read_file]", true, &[]);
        let fresh_t3 = mk_turn("t3", "[tool_use name=Bash]", true, &[]);

        let out = fold_thread_turns_for_compact(
            vec![survivor, dup_t1, dup_own, fresh_t3],
            V9_TURN_CHUNK_BYTES,
        );
        assert_eq!(out.turns.len(), 1);
        assert_eq!(out.absorbed.len(), 3);
        assert_eq!(out.folded_count, 3);
        assert!(out.turns[0].modified.is_some());
        assert_eq!(
            out.turns[0].memory.content,
            "Inspect auth\n[folded 3 tool steps: read_file x2, Bash x1]"
        );

        // If ONLY already-folded duplicates arrive, survivor stays unmodified and
        // steps stay at 2 while duplicates are still absorbed for tombstoning.
        let survivor2 = mk_turn(
            "t0",
            "Inspect auth\n[folded 2 tool steps: read_file x2]",
            false,
            &["t1", "t2"],
        );
        let dup_only = mk_turn("t2", "[tool_use name=read_file]", true, &[]);
        let out2 = fold_thread_turns_for_compact(vec![survivor2, dup_only], V9_TURN_CHUNK_BYTES);
        assert_eq!(out2.turns.len(), 1);
        assert_eq!(out2.absorbed.len(), 1);
        assert!(out2.turns[0].modified.is_none());
        assert_eq!(
            out2.turns[0].memory.content,
            "Inspect auth\n[folded 2 tool steps: read_file x2]"
        );
    }
}
