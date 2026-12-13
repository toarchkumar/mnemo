//! Unified internal handle wrapper for exclusive [`mnemo_engine::Mnemo`] and
//! shared [`mnemo_engine::SharedMnemo`] instances.
//!
//! Kept behind `Arc<Mutex<Option<HandleState>>>` so concurrent `Promise.all`
//! calls from JavaScript serialize cleanly without UB or panics, `close()` is
//! idempotent, and zeroized secret material is scrubbed immediately on close.

use std::path::Path;
use std::sync::Arc;

use mnemo_engine::{
    keys, CompactReport, Embedder, KdfParams, Mnemo, MnemoConfig, MnemoError, SharedMnemo,
    SharedOptions,
};
use napi::Result;

use crate::error::{invalid_err, read_only_err, to_napi};
use crate::types::SecretMaterial;

/// Either an exclusive single-process [`Mnemo`] handle or a multi-process
/// [`SharedMnemo`] handle.
pub enum DbHandle {
    Exclusive(Box<Mnemo>),
    Shared(Box<SharedMnemo>),
}

/// Mutable state stored inside `Arc<Mutex<Option<HandleState>>>`.
pub struct HandleState {
    pub handle: DbHandle,
    pub path: String,
    pub read_only: bool,
    pub secret: Option<SecretMaterial>,
    pub shared_opts: SharedOptions,
}

impl HandleState {
    /// Execute a read-only closure against the underlying [`Mnemo`] engine.
    pub fn with_read<R>(
        &mut self,
        f: impl FnOnce(&mut Mnemo) -> mnemo_engine::Result<R>,
    ) -> Result<R> {
        match &mut self.handle {
            DbHandle::Exclusive(db) => f(db).map_err(to_napi),
            DbHandle::Shared(sh) => sh.read(f).map_err(to_napi),
        }
    }

    /// Execute a mutating closure against the underlying [`Mnemo`] engine.
    pub fn with_write<R>(
        &mut self,
        f: impl FnOnce(&mut Mnemo) -> mnemo_engine::Result<R>,
    ) -> Result<R> {
        if self.read_only {
            return Err(read_only_err("cannot write to a read-only handle"));
        }
        match &mut self.handle {
            DbHandle::Exclusive(db) => f(db).map_err(to_napi),
            DbHandle::Shared(sh) => sh.write(f).map_err(to_napi),
        }
    }

    /// Flush pending writes on an exclusive handle (no-op on shared handles,
    /// where each write commits atomically).
    pub fn flush(&mut self) -> Result<()> {
        if self.read_only {
            return Err(read_only_err("cannot flush a read-only handle"));
        }
        match &mut self.handle {
            DbHandle::Exclusive(db) => db.flush().map_err(to_napi),
            DbHandle::Shared(_) => Ok(()),
        }
    }

    /// Register a shared [`Embedder`] on the handle.
    pub fn set_embedder<E: Embedder + 'static>(&mut self, embedder: E) -> Result<()> {
        match &mut self.handle {
            DbHandle::Exclusive(db) => db.set_embedder(embedder).map_err(to_napi),
            DbHandle::Shared(sh) => sh.set_embedder(embedder).map_err(to_napi),
        }
    }

    /// Return the currently registered embedder, if any.
    pub fn embedder_arc(&self) -> Option<Arc<dyn Embedder>> {
        match &self.handle {
            DbHandle::Exclusive(db) => db.embedder_arc(),
            DbHandle::Shared(sh) => sh.embedder_arc(),
        }
    }

    /// Flush and close the handle, releasing the file lock and scrubbing any
    /// retained secret material immediately.
    pub fn close(mut self) -> Result<()> {
        self.secret = None;
        match self.handle {
            DbHandle::Exclusive(db) => db.close().map_err(to_napi),
            DbHandle::Shared(sh) => sh.close().map_err(to_napi),
        }
    }
}

/// Compact an open handle cleanly by releasing exclusive locks (if exclusive),
/// running `Mnemo::compact_file*`, and reopening with the same embedder.
pub fn compact_handle_slot(slot: &mut Option<HandleState>) -> Result<CompactReport> {
    let state = slot
        .take()
        .ok_or_else(|| crate::error::closed_err("Mnemo"))?;
    if state.read_only {
        *slot = Some(state);
        return Err(read_only_err("cannot compact a read-only handle"));
    }

    let secret = match state.secret.clone() {
        Some(s) => s,
        None => {
            *slot = Some(state);
            return Err(invalid_err(
                "compact: no secret available on handle; call compactFile(path, passphraseOrKey) instead",
            ));
        }
    };

    match state.handle {
        DbHandle::Shared(sh) => {
            // Shared handles do not hold the file lock across calls; compact
            // via the lock-waiting path and keep the shared handle alive.
            let report = match &secret {
                SecretMaterial::Passphrase(pp) => {
                    Mnemo::compact_file_waiting(&state.path, pp.as_str(), state.shared_opts.clone())
                }
                SecretMaterial::Key(k) => {
                    Mnemo::compact_file_waiting_with_key(&state.path, k, state.shared_opts.clone())
                }
            };
            *slot = Some(HandleState {
                handle: DbHandle::Shared(sh),
                path: state.path,
                read_only: state.read_only,
                secret: Some(secret),
                shared_opts: state.shared_opts,
            });
            report.map_err(to_napi)
        }
        DbHandle::Exclusive(db) => {
            let saved_embedder = db.embedder_arc();
            let path = state.path;
            let shared_opts = state.shared_opts;
            if let Err(close_err) = db.close() {
                if let Ok(mut reopened) = match &secret {
                    SecretMaterial::Passphrase(pp) => Mnemo::open(&path, pp.as_str()),
                    SecretMaterial::Key(k) => Mnemo::open_with_key(&path, k),
                } {
                    if let Some(emb) = saved_embedder {
                        let _ = reopened.set_embedder(ArcEmbedder(emb));
                    }
                    *slot = Some(HandleState {
                        handle: DbHandle::Exclusive(Box::new(reopened)),
                        path,
                        read_only: false,
                        secret: Some(secret),
                        shared_opts,
                    });
                }
                return Err(to_napi(close_err));
            }

            let compact_res = match &secret {
                SecretMaterial::Passphrase(pp) => Mnemo::compact_file(&path, pp.as_str()),
                SecretMaterial::Key(k) => Mnemo::compact_file_with_key(&path, k),
            };

            let reopen_res = match &secret {
                SecretMaterial::Passphrase(pp) => Mnemo::open(&path, pp.as_str()),
                SecretMaterial::Key(k) => Mnemo::open_with_key(&path, k),
            };

            match (compact_res, reopen_res) {
                (Ok(report), Ok(mut reopened)) => {
                    reopened.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());
                    if let Some(emb) = saved_embedder {
                        // Re-attach the previously registered embedder via Arc wrapper.
                        reopened.set_embedder(ArcEmbedder(emb)).map_err(to_napi)?;
                    }
                    *slot = Some(HandleState {
                        handle: DbHandle::Exclusive(Box::new(reopened)),
                        path,
                        read_only: false,
                        secret: Some(secret),
                        shared_opts,
                    });
                    Ok(report)
                }
                (Err(compact_err), Ok(mut reopened)) => {
                    reopened.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());
                    // RB-027.2: restore the exclusive handle on compaction failure
                    // so the caller's handle does not become permanently closed.
                    if let Some(emb) = saved_embedder {
                        let _ = reopened.set_embedder(ArcEmbedder(emb));
                    }
                    *slot = Some(HandleState {
                        handle: DbHandle::Exclusive(Box::new(reopened)),
                        path,
                        read_only: false,
                        secret: Some(secret),
                        shared_opts,
                    });
                    Err(to_napi(compact_err))
                }
                (Err(compact_err), Err(_)) => Err(to_napi(compact_err)),
                (Ok(_), Err(reopen_err)) => Err(to_napi(reopen_err)),
            }
        }
    }
}

/// Thin `Arc<dyn Embedder>` adapter so a saved embedder can be re-attached
/// across reopen (e.g. after `compact()`).
pub struct ArcEmbedder(pub Arc<dyn Embedder>);

impl Embedder for ArcEmbedder {
    fn identity(&self) -> mnemo_engine::EmbedderIdentity {
        self.0.identity()
    }

    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        self.0.embed(texts)
    }

    fn embed_query(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        self.0.embed_query(texts)
    }

    fn query_keywords(&self, query: &str) -> Option<String> {
        self.0.query_keywords(query)
    }
}

/// Resolve a secret from explicit passphrase, explicit 32-byte key, or the OS
/// keychain / env key resolver. Never echoes secret bytes in error messages.
pub fn resolve_secret(
    path: &Path,
    explicit: Option<SecretMaterial>,
) -> mnemo_engine::Result<SecretMaterial> {
    if let Some(sec) = explicit {
        return Ok(sec);
    }
    let store = keys::default_store();
    match keys::resolve(path, store.as_deref(), keys::CLI_COMMAND_TIMEOUT)? {
        keys::Resolution::Found(res) => match res.secret {
            keys::Secret::Passphrase(pp) => Ok(SecretMaterial::Passphrase(pp)),
            keys::Secret::Key(k) => Ok(SecretMaterial::Key(k)),
        },
        keys::Resolution::NoSource { .. } => Err(MnemoError::Invalid(format!(
            "no secret available for {}: pass passphrase/key or store the key in the OS keychain",
            path.display()
        ))),
    }
}

/// Resolve strictly from the OS keychain (`openWithKeychain`), failing cleanly
/// if no OS keychain store is compiled or no entry exists for `path`.
pub fn resolve_keychain_secret(path: &Path) -> mnemo_engine::Result<SecretMaterial> {
    let store = keys::default_store().ok_or_else(|| {
        MnemoError::Unsupported(
            "OS keychain support is not enabled in this build (compile with feature 'keychain')"
                .into(),
        )
    })?;
    match keys::resolve(path, Some(store.as_ref()), keys::CLI_COMMAND_TIMEOUT)? {
        keys::Resolution::Found(res) => match res.secret {
            keys::Secret::Passphrase(pp) => Ok(SecretMaterial::Passphrase(pp)),
            keys::Secret::Key(k) => Ok(SecretMaterial::Key(k)),
        },
        keys::Resolution::NoSource { .. } => Err(MnemoError::NotFound(format!(
            "no keychain secret stored for {}",
            path.display()
        ))),
    }
}

/// Create a brand-new encrypted `.mnemo` database.
pub fn create_handle(
    path: String,
    secret: SecretMaterial,
    dimensions: usize,
    kdf: KdfParams,
) -> Result<HandleState> {
    let cfg = MnemoConfig {
        dimensions,
        kdf,
        ..Default::default()
    };
    let mut db = match &secret {
        SecretMaterial::Passphrase(pp) => Mnemo::create(&path, pp.as_str(), cfg),
        SecretMaterial::Key(k) => Mnemo::create_with_key(&path, k, cfg),
    }
    .map_err(to_napi)?;
    db.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());
    Ok(HandleState {
        handle: DbHandle::Exclusive(Box::new(db)),
        path,
        read_only: false,
        secret: Some(secret),
        shared_opts: SharedOptions::default(),
    })
}

/// Open an existing `.mnemo` database in exclusive, read-only, or shared mode.
pub fn open_handle(
    path: String,
    explicit_secret: Option<SecretMaterial>,
    keychain_only: bool,
    read_only: bool,
    shared: bool,
    shared_opts: SharedOptions,
) -> Result<HandleState> {
    let p = Path::new(&path);
    let secret = if keychain_only {
        resolve_keychain_secret(p)
    } else {
        resolve_secret(p, explicit_secret)
    }
    .map_err(to_napi)?;

    if shared {
        if read_only {
            return Err(invalid_err(
                "cannot combine shared: true with readOnly: true; use openShared or open({ readOnly: true })",
            ));
        }
        let mut sh = match &secret {
            SecretMaterial::Passphrase(pp) => {
                Mnemo::open_shared(p, pp.as_str(), shared_opts.clone())
            }
            SecretMaterial::Key(k) => Mnemo::open_shared_with_key(p, k, shared_opts.clone()),
        }
        .map_err(to_napi)?;
        sh.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());
        return Ok(HandleState {
            handle: DbHandle::Shared(Box::new(sh)),
            path,
            read_only: false,
            secret: Some(secret),
            shared_opts,
        });
    }

    let mut db = if read_only {
        match &secret {
            SecretMaterial::Passphrase(pp) => Mnemo::open_read_only(&path, pp.as_str()),
            SecretMaterial::Key(k) => Mnemo::open_read_only_with_key(&path, k),
        }
    } else {
        match &secret {
            SecretMaterial::Passphrase(pp) => Mnemo::open(&path, pp.as_str()),
            SecretMaterial::Key(k) => Mnemo::open_with_key(&path, k),
        }
    }
    .map_err(to_napi)?;
    db.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());

    Ok(HandleState {
        handle: DbHandle::Exclusive(Box::new(db)),
        path,
        read_only,
        secret: Some(secret),
        shared_opts,
    })
}
