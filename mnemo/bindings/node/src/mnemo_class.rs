//! NAPI-RS v3 `Mnemo` class — async-first encrypted single-file agent memory.
//!
//! All heavy/I/O operations run on libuv's thread pool via [`AsyncWork`] (zero
//! Tokio dependency) and serialize safely through `Arc<Mutex<Option<HandleState>>>`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mnemo_engine::{
    confirmed_empty_hint, BriefOptions, CachePutOpts, ConfirmOpts, EssenceOpKind, EssenceSection,
    Memory, MemoryPatch, RecallRequest, SemanticCachePutOpts, ThreadSearchRequest, TurnPolicy,
    VisibilitySet, WhyOptions, DEFAULT_BRIEF_BUDGET_BYTES, DEFAULT_SEMANTIC_THRESHOLD,
    DEFAULT_WHY_BUDGET_BYTES, ESSENCE_DEFAULT_RENDER_BYTES, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_VISIBILITY,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::{Map, Value};

use crate::embedder::JsEmbedder;
use crate::error::{closed_err, invalid_err, poisoned_err, to_napi, AsyncWork};
use crate::handle::{compact_handle_slot, create_handle, open_handle, HandleState};
use crate::types::{
    apply_memory_opts, build_inline_confirm_opts, build_shared_options, confirm_keyed_if_needed,
    extract_opt_vector, extract_vector, parse_commit_batch_input, parse_essence_scope,
    parse_essence_section, parse_filter, parse_kdf, parse_memory_type, parse_ulid,
    parse_visibility_set, validate_visibility, write_outcome_str, BriefOptionsObj, BriefReportObj,
    CachePutOptions, CacheStatsObj, CacheValueObj, CommitBatchInput, CommitReportObj,
    CompactReportObj, ConfirmOptions, CreateOptions, DbStats, EmbedderIdentityInput,
    EssenceAddOptions, EssenceRenderOptions, EssenceUpdateOptions, IngestReportObj,
    KeychainOpenOptions, KeyedWriteResult, MemoryObject, OpenOptions, PinnedOptions,
    PinnedReportObj, PolicyInspectionObj, RecallHit, RecallOptions, RecallResponseObj,
    RememberOptions, RememberTextOptions, SecretMaterial, SemanticCacheGetOptions,
    SemanticCachePutOptions, SharedOpenOptions, SnapshotObject, ThreadReadOptions,
    ThreadReadResultObj, ThreadSearchHitObj, ThreadSearchOptions, ThreadSummaryObj,
    ThreadTurnInput, UpdateOptions, VectorInput, VerifyReportObj, WhyOptionsObj, WhyReportObj,
    WikiRenderResultObj,
};

type PassphraseOrOpenOpts = Either<String, OpenOptions>;
type PassphraseOrSharedOpts = Either<String, SharedOpenOptions>;
type DimsOrCreateOpts = Either<u32, CreateOptions>;
type BytesOrString = Either<Buffer, String>;

fn extract_open_args(
    passphrase_or_opts: Option<PassphraseOrOpenOpts>,
) -> Result<(
    Option<SecretMaterial>,
    bool,
    bool,
    mnemo_engine::SharedOptions,
)> {
    match passphrase_or_opts {
        None => Ok((None, false, false, mnemo_engine::SharedOptions::default())),
        Some(Either::A(pp)) => Ok((
            Some(SecretMaterial::from_passphrase(pp)),
            false,
            false,
            mnemo_engine::SharedOptions::default(),
        )),
        Some(Either::B(opts)) => {
            if opts.passphrase.is_some() && opts.key.is_some() {
                return Err(invalid_err("open: pass either passphrase or key, not both"));
            }
            let secret = if let Some(k) = opts.key {
                Some(SecretMaterial::from_key_bytes(k.as_ref())?)
            } else {
                opts.passphrase.map(SecretMaterial::from_passphrase)
            };
            let shared_opts = build_shared_options(opts.allow_network_fs, opts.lock_timeout_ms);
            Ok((
                secret,
                opts.read_only.unwrap_or(false),
                opts.shared.unwrap_or(false),
                shared_opts,
            ))
        }
    }
}

fn build_recall_request(
    vector: Vec<f32>,
    opts: RecallOptions,
) -> Result<(RecallRequest, VisibilitySet, bool)> {
    let vis = parse_visibility_set(opts.visibility)?;
    let confirmed_only = opts.confirmed_only.unwrap_or(false);
    let mut req = RecallRequest::new(vector)
        .visibility(vis)
        .top_k(opts.top_k.unwrap_or(10) as usize);
    if confirmed_only {
        req = req.confirmed_only(true);
    }
    if let Some(mb) = opts.max_bytes {
        req = req.max_bytes(mb as usize);
    }
    if let Some(types) = opts.memory_types {
        let mut parsed = Vec::with_capacity(types.len());
        for t in &types {
            parsed.push(parse_memory_type(t)?);
        }
        req = req.types(parsed);
    }
    if let Some(a) = opts.agent_id {
        req = req.agent(a);
    }
    if let Some(f) = opts.filter {
        req = req.filter(parse_filter(f)?);
    }
    if let Some(kw) = opts.keywords {
        req = req.keywords(kw);
    }
    if let Some(track) = opts.track_access {
        req = req.track_access(track);
    }
    Ok((req, vis, confirmed_only))
}

fn extract_bytes(input: BytesOrString) -> Vec<u8> {
    match input {
        Either::A(buf) => buf.as_ref().to_vec(),
        Either::B(s) => s.into_bytes(),
    }
}

/// Encrypted, single-file agent-memory database (`Mnemo`).
#[napi(js_name = "Mnemo")]
pub struct JsMnemo {
    inner: Arc<Mutex<Option<HandleState>>>,
}

impl JsMnemo {
    fn from_state(state: HandleState) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(state))),
        }
    }
}

#[napi]
impl JsMnemo {
    // =====================================================================
    // Factories (async on libuv + openSync escape hatch)
    // =====================================================================

    /// Create a brand-new encrypted `.mnemo` database asynchronously.
    ///
    /// `opts` accepts either a numeric `dimensions` shorthand or a `CreateOptions`
    /// object (`{ dimensions?, kdf?, key? }`). Default dimensions: `384`.
    #[napi]
    pub fn create(
        path: String,
        passphrase: String,
        opts: Option<DimsOrCreateOpts>,
    ) -> Result<AsyncTask<AsyncWork<JsMnemo>>> {
        let (dimensions, kdf, secret) = match opts {
            None => (
                384usize,
                mnemo_engine::KdfParams::default(),
                SecretMaterial::from_passphrase(passphrase),
            ),
            Some(Either::A(dims)) => (
                dims as usize,
                mnemo_engine::KdfParams::default(),
                SecretMaterial::from_passphrase(passphrase),
            ),
            Some(Either::B(co)) => {
                let dims = co.dimensions.unwrap_or(384) as usize;
                let kdf = parse_kdf(co.kdf.as_deref())?;
                let sec = if let Some(k) = co.key {
                    SecretMaterial::from_key_bytes(k.as_ref())?
                } else {
                    SecretMaterial::from_passphrase(passphrase)
                };
                (dims, kdf, sec)
            }
        };
        Ok(AsyncWork::spawn(move || {
            let state = create_handle(path, secret, dimensions, kdf)?;
            Ok(JsMnemo::from_state(state))
        }))
    }

    /// Open an existing `.mnemo` database asynchronously.
    ///
    /// `passphraseOrOpts` may be a passphrase string, an `OpenOptions` object
    /// (`{ passphrase?, key?, readOnly?, shared?, allowNetworkFs?, lockTimeoutMs? }`),
    /// or omitted to resolve the key via the OS keychain / environment.
    #[napi]
    pub fn open(
        path: String,
        passphrase_or_opts: Option<PassphraseOrOpenOpts>,
    ) -> Result<AsyncTask<AsyncWork<JsMnemo>>> {
        let (secret, read_only, shared, shared_opts) = extract_open_args(passphrase_or_opts)?;
        Ok(AsyncWork::spawn(move || {
            let state = open_handle(path, secret, false, read_only, shared, shared_opts)?;
            Ok(JsMnemo::from_state(state))
        }))
    }

    /// Open an existing `.mnemo` database using a secret stored in the OS keychain.
    #[napi]
    pub fn open_with_keychain(
        path: String,
        opts: Option<KeychainOpenOptions>,
    ) -> Result<AsyncTask<AsyncWork<JsMnemo>>> {
        let opts = opts.unwrap_or_default();
        let read_only = opts.read_only.unwrap_or(false);
        let shared = opts.shared.unwrap_or(false);
        let shared_opts = build_shared_options(opts.allow_network_fs, opts.lock_timeout_ms);
        Ok(AsyncWork::spawn(move || {
            let state = open_handle(path, None, true, read_only, shared, shared_opts)?;
            Ok(JsMnemo::from_state(state))
        }))
    }

    /// Open an existing `.mnemo` database in multi-process shared mode (`SharedMnemo`).
    #[napi]
    pub fn open_shared(
        path: String,
        passphrase_or_opts: Option<PassphraseOrSharedOpts>,
    ) -> Result<AsyncTask<AsyncWork<JsMnemo>>> {
        let (secret, shared_opts) = match passphrase_or_opts {
            None => (None, mnemo_engine::SharedOptions::default()),
            Some(Either::A(pp)) => (
                Some(SecretMaterial::from_passphrase(pp)),
                mnemo_engine::SharedOptions::default(),
            ),
            Some(Either::B(opts)) => {
                if opts.passphrase.is_some() && opts.key.is_some() {
                    return Err(invalid_err(
                        "openShared: pass either passphrase or key, not both",
                    ));
                }
                let sec = if let Some(k) = opts.key {
                    Some(SecretMaterial::from_key_bytes(k.as_ref())?)
                } else {
                    opts.passphrase.map(SecretMaterial::from_passphrase)
                };
                (
                    sec,
                    build_shared_options(opts.allow_network_fs, opts.lock_timeout_ms),
                )
            }
        };
        Ok(AsyncWork::spawn(move || {
            let state = open_handle(path, secret, false, false, true, shared_opts)?;
            Ok(JsMnemo::from_state(state))
        }))
    }

    /// Synchronous escape hatch for small CLI scripts: open an existing database
    /// on the calling thread. Prefer `await Mnemo.open(...)` in servers.
    #[napi]
    pub fn open_sync(
        path: String,
        passphrase_or_opts: Option<PassphraseOrOpenOpts>,
    ) -> Result<JsMnemo> {
        let (secret, read_only, shared, shared_opts) = extract_open_args(passphrase_or_opts)?;
        let state = open_handle(path, secret, false, read_only, shared, shared_opts)?;
        Ok(JsMnemo::from_state(state))
    }

    // =====================================================================
    // Embedder registration
    // =====================================================================

    /// Load (downloading once if absent) and register the built-in Candle
    /// embedder (`snowflake-arctic-embed-xs`, 384-dim) asynchronously on libuv.
    #[napi]
    pub fn use_builtin_embedder(&self) -> AsyncTask<AsyncWork<()>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            #[cfg(feature = "embed-candle")]
            {
                let emb =
                    mnemo_engine::BuiltinEmbedder::load_or_install(&mut |_| {}).map_err(to_napi)?;
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                state.set_embedder(emb)?;
                Ok(())
            }
            #[cfg(not(feature = "embed-candle"))]
            {
                let _ = inner;
                Err(to_napi(mnemo_engine::MnemoError::Unsupported(
                    "built-in embedder is not compiled in this build (missing 'embed-candle' feature)".into(),
                )))
            }
        })
    }

    /// Register a custom JS embedder callback (sync or async) backed by a
    /// NAPI-RS v3 weak, leak-free `ThreadsafeFunction`.
    #[napi]
    pub fn set_embedder(
        &self,
        callback: Function<'_, FnArgs<(Vec<String>,)>, Unknown<'static>>,
        identity: EmbedderIdentityInput,
        query_callback: Option<Function<'_, FnArgs<(Vec<String>,)>, Unknown<'static>>>,
    ) -> Result<()> {
        let query_convention = match (&query_callback, identity.query_convention) {
            (Some(_), Some(c)) if !c.is_empty() => c,
            (None, None) => String::new(),
            (None, Some(c)) if c.is_empty() => String::new(),
            _ => {
                return Err(invalid_err(
                    "pass queryCallback and queryConvention together, or neither",
                ))
            }
        };
        let eid = mnemo_engine::EmbedderIdentity {
            name: identity.name,
            dimensions: identity.dimensions as usize,
            normalize: identity.normalize.unwrap_or(true),
            query_convention,
        };
        let emb = JsEmbedder::new(callback, query_callback, eid)?;
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
        state.set_embedder(emb)?;
        Ok(())
    }

    // =====================================================================
    // Core CRUD & Recall
    // =====================================================================

    /// Store a memory with an explicit vector (`Float32Array | number[]`).
    #[napi]
    pub fn remember(
        &self,
        content: String,
        vector: VectorInput,
        opts: Option<RememberOptions>,
    ) -> Result<AsyncTask<AsyncWork<String>>> {
        let vec = extract_vector(vector);
        let opts = opts.unwrap_or_default();
        let mt = parse_memory_type(opts.memory_type.as_deref().unwrap_or("semantic"))?;
        let confirm_opts = build_inline_confirm_opts(opts.confirm, opts.confirmed_by);
        let mem = apply_memory_opts(
            Memory::new(content, mt, vec),
            opts.importance,
            opts.agent_id,
            opts.session_id,
            opts.ttl_secs,
            opts.shared,
            opts.metadata,
            opts.visibility,
            opts.as_of,
            opts.review_by,
            opts.refs,
            opts.links,
            opts.epistemic,
            opts.confirm,
            opts.pinned,
            opts.pin_scope,
        )?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let id = state.with_write(|db| {
                let id = db.remember(mem)?;
                if let Some(co) = confirm_opts {
                    db.confirm_memory(&id.to_string(), co)?;
                }
                Ok(id)
            })?;
            Ok(id.to_string())
        }))
    }

    /// Store a text memory, embedding via the registered embedder.
    /// If `opts.key` is supplied, performs a keyed upsert and returns the ULID.
    #[napi]
    pub fn remember_text(
        &self,
        text: String,
        opts: Option<RememberTextOptions>,
    ) -> Result<AsyncTask<AsyncWork<String>>> {
        let opts = opts.unwrap_or_default();
        let mt = parse_memory_type(opts.memory_type.as_deref().unwrap_or("semantic"))?;
        let key = opts.key;
        let confirm_opts = build_inline_confirm_opts(opts.confirm, opts.confirmed_by);
        let base = apply_memory_opts(
            Memory::new(text.clone(), mt, Vec::new()),
            opts.importance,
            opts.agent_id,
            opts.session_id,
            opts.ttl_secs,
            opts.shared,
            opts.metadata,
            opts.visibility,
            opts.as_of,
            opts.review_by,
            opts.refs,
            opts.links,
            opts.epistemic,
            opts.confirm,
            opts.pinned,
            opts.pin_scope,
        )?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            // RB-028.1: enforce active policy.privacy text rules BEFORE calling
            // the JS embedder so raw PII/secrets never leave the process and
            // redacted vectors match redacted content.
            let (emb, clean_text) = {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                let emb = state.embedder_arc().ok_or_else(|| {
                    invalid_err(
                        "rememberText requires setEmbedder(...) or useBuiltinEmbedder() first",
                    )
                })?;
                let clean = state.with_read(|db| db.enforce_text_for_write(&text, None))?;
                (emb, clean)
            };
            let eid = emb.identity();
            let mut vs = emb.embed(&[clean_text.as_str()]).map_err(to_napi)?;
            let v = vs
                .pop()
                .ok_or_else(|| invalid_err("embedder returned no vector for input text"))?;
            let mut mem = base;
            mem.content = clean_text;
            mem.vector = v;

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let id = match key {
                None => state.with_write(|db| {
                    let mut mem = mem;
                    db.enforce_write_policy(&mut mem, None)?;
                    db.ensure_embedder_identity(&eid)?;
                    let id = db.remember(mem)?;
                    if let Some(co) = confirm_opts {
                        db.confirm_memory(&id.to_string(), co)?;
                    }
                    Ok(id)
                })?,
                Some(k) => state.with_write(|db| {
                    let mut mem = mem;
                    db.enforce_write_policy(&mut mem, None)?;
                    db.ensure_embedder_identity(&eid)?;
                    let (id, outcome) = db.remember_keyed(mem, &k)?;
                    if let Some(co) = confirm_opts {
                        confirm_keyed_if_needed(db, &id, outcome, co)?;
                    }
                    Ok(id)
                })?,
            };
            Ok(id.to_string())
        }))
    }

    /// Store or supersede a keyed memory (`_mnemo.key`), using an optional
    /// explicit `vector` or the registered embedder. Returns `{ id, outcome }`.
    #[napi]
    pub fn remember_keyed(
        &self,
        key: String,
        text: String,
        opts: Option<RememberOptions>,
        vector: Option<VectorInput>,
    ) -> Result<AsyncTask<AsyncWork<KeyedWriteResult>>> {
        let opts = opts.unwrap_or_default();
        let mt = parse_memory_type(opts.memory_type.as_deref().unwrap_or("semantic"))?;
        let explicit_vec = extract_opt_vector(vector);
        let confirm_opts = build_inline_confirm_opts(opts.confirm, opts.confirmed_by);
        let base = apply_memory_opts(
            Memory::new(text.clone(), mt, Vec::new()),
            opts.importance,
            opts.agent_id,
            opts.session_id,
            opts.ttl_secs,
            opts.shared,
            opts.metadata,
            opts.visibility,
            opts.as_of,
            opts.review_by,
            opts.refs,
            opts.links,
            opts.epistemic,
            opts.confirm,
            opts.pinned,
            opts.pin_scope,
        )?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let (vec, eid, clean_text) = match explicit_vec {
                Some(v) => (v, None, text),
                None => {
                    // RB-028.1: enforce policy.privacy text rules BEFORE calling JS embedder.
                    let (emb, clean) = {
                        let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                        let emb = state.embedder_arc().ok_or_else(|| {
                            invalid_err(
                                "rememberKeyed requires setEmbedder(...), useBuiltinEmbedder(), or an explicit vector",
                            )
                        })?;
                        let clean = state.with_read(|db| db.enforce_text_for_write(&text, None))?;
                        (emb, clean)
                    };
                    let id = emb.identity();
                    let mut vs = emb.embed(&[clean.as_str()]).map_err(to_napi)?;
                    let v = vs
                        .pop()
                        .ok_or_else(|| invalid_err("embedder returned no vector for input text"))?;
                    (v, Some(id), clean)
                }
            };
            let mut mem = base;
            mem.content = clean_text;
            mem.vector = vec;

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let (id, outcome) = state.with_write(|db| {
                let mut mem = mem;
                db.enforce_write_policy(&mut mem, None)?;
                if let Some(ref e) = eid {
                    db.ensure_embedder_identity(e)?;
                }
                let (id, outcome) = db.remember_keyed(mem, &key)?;
                if let Some(co) = confirm_opts {
                    confirm_keyed_if_needed(db, &id, outcome, co)?;
                }
                Ok((id, outcome))
            })?;
            Ok(KeyedWriteResult {
                id: id.to_string(),
                outcome: write_outcome_str(outcome),
            })
        }))
    }

    /// Update an existing memory by ULID (`content`, `vector`, `importance`,
    /// `ttlSecs`/`clearTtl`, `metadataSet`, `metadataRemove`, `visibility`).
    /// Re-embeds automatically if `content` is given without `vector`.
    #[napi]
    pub fn update(&self, id: String, opts: UpdateOptions) -> Result<AsyncTask<AsyncWork<String>>> {
        let uid = parse_ulid(&id)?;
        let explicit_vec = extract_opt_vector(opts.vector);
        let content = opts.content;
        let importance = opts.importance.map(|v| v as f32);
        let ttl_patch = if opts.clear_ttl.unwrap_or(false) {
            Some(None)
        } else {
            opts.ttl_secs.map(Some)
        };
        let metadata_set = match opts.metadata_set {
            Some(v) => {
                let obj = v
                    .as_object()
                    .ok_or_else(|| invalid_err("update.metadataSet must be a plain object"))?;
                Some(obj.clone())
            }
            None => None,
        };
        let metadata_remove = opts.metadata_remove;
        let mut caller_keys_map = Map::new();
        if let Some(vis) = opts.visibility {
            let valid = validate_visibility(&vis)?;
            caller_keys_map.insert(MNEMO_META_VISIBILITY.into(), Value::String(valid));
        }
        // RB-028.4: pinned / pinScope (including pinned: false or pinScope: null to unpin/clear).
        match (opts.pinned, opts.pin_scope) {
            (Some(false), Some(Either::A(ref s))) if !s.trim().is_empty() => {
                return Err(invalid_err(
                    "update: cannot pass both pinned=false and non-empty pinScope",
                ));
            }
            (Some(false), _) => {
                caller_keys_map.insert(MNEMO_META_PINNED.into(), Value::Null);
                caller_keys_map.insert(MNEMO_META_PIN_SCOPE.into(), Value::Null);
            }
            (pinned_opt, Some(Either::B(_))) => {
                caller_keys_map.insert(MNEMO_META_PIN_SCOPE.into(), Value::Null);
                if pinned_opt == Some(true) {
                    caller_keys_map.insert(MNEMO_META_PINNED.into(), Value::Bool(true));
                }
            }
            (pinned_opt, Some(Either::A(raw))) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    caller_keys_map.insert(MNEMO_META_PIN_SCOPE.into(), Value::Null);
                    if pinned_opt == Some(true) {
                        caller_keys_map.insert(MNEMO_META_PINNED.into(), Value::Bool(true));
                    }
                } else {
                    mnemo_engine::check_caller_key(
                        MNEMO_META_PIN_SCOPE,
                        &Value::String(trimmed.clone()),
                    )
                    .map_err(invalid_err)?;
                    caller_keys_map.insert(MNEMO_META_PINNED.into(), Value::Bool(true));
                    caller_keys_map.insert(MNEMO_META_PIN_SCOPE.into(), Value::String(trimmed));
                }
            }
            (Some(true), None) => {
                caller_keys_map.insert(MNEMO_META_PINNED.into(), Value::Bool(true));
            }
            (None, None) => {}
        }
        let caller_keys = (!caller_keys_map.is_empty()).then_some(caller_keys_map);
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            // Re-embed outside handle lock if content changed without an explicit vector,
            // enforcing policy.privacy text rules BEFORE calling JS embedder (`RB-028.1`).
            let (content, vector) = match (content, explicit_vec) {
                (c, Some(v)) => (c, Some(v)),
                (Some(new_text), None) => {
                    let (emb, clean) = {
                        let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                        let emb = state.embedder_arc().ok_or_else(|| {
                            invalid_err(
                                "update with content requires an explicit vector or a registered embedder",
                            )
                        })?;
                        let clean =
                            state.with_read(|db| db.enforce_text_for_write(&new_text, None))?;
                        (emb, clean)
                    };
                    let mut vs = emb.embed(&[clean.as_str()]).map_err(to_napi)?;
                    let v = vs.pop().ok_or_else(|| {
                        invalid_err("embedder returned no vector for updated content")
                    })?;
                    (Some(clean), Some(v))
                }
                (None, None) => (None, None),
            };

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let outcome = state.with_write(|db| {
                // Merge metadata_set / metadata_remove onto existing user metadata if either was provided.
                let merged_meta = if metadata_set.is_some() || metadata_remove.is_some() {
                    let existing = db.get(&uid)?;
                    let mut map: Map<String, Value> = existing
                        .metadata
                        .into_iter()
                        .filter(|(k, _)| !k.starts_with("_mnemo."))
                        .collect();
                    if let Some(rm) = metadata_remove {
                        for k in rm {
                            map.remove(&k);
                        }
                    }
                    if let Some(add) = metadata_set {
                        for (k, v) in add {
                            map.insert(k, v);
                        }
                    }
                    Some(map)
                } else {
                    None
                };

                let patch = MemoryPatch {
                    content,
                    vector,
                    importance,
                    memory_type: None,
                    metadata: merged_meta,
                    ttl_secs: ttl_patch,
                    caller_keys,
                };
                db.update(&uid, patch)
            })?;
            Ok(write_outcome_str(outcome))
        }))
    }

    /// Fetch one memory by ULID asynchronously.
    #[napi]
    pub fn get(&self, id: String) -> Result<AsyncTask<AsyncWork<MemoryObject>>> {
        let uid = parse_ulid(&id)?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let m = state.with_read(|db| db.get(&uid))?;
            Ok(m.into())
        }))
    }

    /// Soft-delete a memory by ULID asynchronously.
    #[napi]
    pub fn delete(&self, id: String) -> Result<AsyncTask<AsyncWork<()>>> {
        let uid = parse_ulid(&id)?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            state.with_write(|db| db.delete(&uid))
        }))
    }

    /// Alias for [`JsMnemo::delete`].
    #[napi]
    pub fn forget(&self, id: String) -> Result<AsyncTask<AsyncWork<()>>> {
        self.delete(id)
    }

    /// Return the full version chain for a keyed fact, newest first.
    #[napi]
    pub fn history(
        &self,
        key: String,
        agent_id: Option<String>,
    ) -> AsyncTask<AsyncWork<Vec<MemoryObject>>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let list = state.with_read(|db| db.history(&key, agent_id.as_deref()))?;
            Ok(list.into_iter().map(Into::into).collect())
        })
    }

    /// Return all live (non-deleted) memories in the database.
    #[napi]
    pub fn memories(&self) -> AsyncTask<AsyncWork<Vec<MemoryObject>>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let list = state.with_read(|db| db.memories())?;
            Ok(list.into_iter().map(Into::into).collect())
        })
    }

    /// Multi-signal recall with an explicit query vector (`Float32Array | number[]`).
    #[napi]
    pub fn recall(
        &self,
        vector: VectorInput,
        opts: Option<RecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<Vec<RecallHit>>>> {
        let vec = extract_vector(vector);
        let (req, _vis, _confirmed_only) = build_recall_request(vec, opts.unwrap_or_default())?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let hits = state.with_read(|db| db.recall(&req))?;
            Ok(hits.into_iter().map(Into::into).collect())
        }))
    }

    /// Budgeted multi-signal recall returning `{ hits, truncated, hint? }`.
    #[napi]
    pub fn recall_budgeted(
        &self,
        vector: VectorInput,
        opts: Option<RecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<RecallResponseObj>>> {
        let vec = extract_vector(vector);
        let (req, vis, confirmed_only) = build_recall_request(vec, opts.unwrap_or_default())?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let (resp, hint) = state.with_read(|db| {
                let resp = db.recall_budgeted(&req)?;
                let hint = if confirmed_only && resp.hits.is_empty() {
                    let unconfirmed = db.count_unconfirmed_live_facts(vis)?;
                    confirmed_empty_hint(unconfirmed)
                } else {
                    None
                };
                Ok((resp, hint))
            })?;
            Ok(RecallResponseObj {
                hits: resp.hits.into_iter().map(Into::into).collect(),
                truncated: resp.truncated,
                hint,
            })
        }))
    }

    /// Recall by natural-language text (uses registered embedder for hybrid
    /// semantic+BM25 recall, or automatic BM25 lexical recall when no embedder
    /// is registered).
    #[napi]
    pub fn recall_text(
        &self,
        query: String,
        opts: Option<RecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<Vec<RecallHit>>>> {
        let opts = opts.unwrap_or_default();
        let has_explicit_kw = opts.keywords.is_some();
        let (base_req, _vis, _confirmed_only) = build_recall_request(Vec::new(), opts)?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let emb = {
                let guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_ref().ok_or_else(|| closed_err("Mnemo"))?;
                state.embedder_arc()
            };

            let mut req = base_req;
            if let Some(embedder) = emb {
                let mut vs = embedder.embed_query(&[query.as_str()]).map_err(to_napi)?;
                let qvec = vs
                    .pop()
                    .ok_or_else(|| invalid_err("embedder returned no vector for query text"))?;
                req.query = qvec;
                req = req.text(&query);
                if !has_explicit_kw {
                    if let Some(auto_kw) = embedder.query_keywords(&query) {
                        req = req.keywords(auto_kw);
                    }
                }
            } else if !has_explicit_kw {
                req = req.keywords(&query);
            }

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let hits = state.with_read(|db| db.recall(&req))?;
            Ok(hits.into_iter().map(Into::into).collect())
        }))
    }

    /// Budgeted recall by text returning `{ hits, truncated, hint? }`.
    #[napi]
    pub fn recall_text_budgeted(
        &self,
        query: String,
        opts: Option<RecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<RecallResponseObj>>> {
        let opts = opts.unwrap_or_default();
        let has_explicit_kw = opts.keywords.is_some();
        let has_agent_scope = opts.agent_id.is_some();
        let (base_req, vis, confirmed_only) = build_recall_request(Vec::new(), opts)?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let emb = {
                let guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_ref().ok_or_else(|| closed_err("Mnemo"))?;
                state.embedder_arc()
            };

            let mut req = base_req;
            if let Some(embedder) = emb {
                let mut vs = embedder.embed_query(&[query.as_str()]).map_err(to_napi)?;
                let qvec = vs
                    .pop()
                    .ok_or_else(|| invalid_err("embedder returned no vector for query text"))?;
                req.query = qvec;
                req = req.text(&query);
                if !has_explicit_kw {
                    if let Some(auto_kw) = embedder.query_keywords(&query) {
                        req = req.keywords(auto_kw);
                    }
                }
            } else if !has_explicit_kw {
                req = req.keywords(&query);
            }

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let (resp, hint) = state.with_read(|db| {
                let resp = db.recall_budgeted(&req)?;
                // When agent-scoped, never leak another agent's unconfirmed
                // record count via the brain-wide hint.
                let hint = if confirmed_only && resp.hits.is_empty() && !has_agent_scope {
                    let unconfirmed = db.count_unconfirmed_live_facts(vis)?;
                    confirmed_empty_hint(unconfirmed)
                } else {
                    None
                };
                Ok((resp, hint))
            })?;
            Ok(RecallResponseObj {
                hits: resp.hits.into_iter().map(Into::into).collect(),
                truncated: resp.truncated,
                hint,
            })
        }))
    }

    /// Persist pending writes atomically through the WAL.
    #[napi]
    pub fn flush(&self) -> AsyncTask<AsyncWork<()>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            state.flush()
        })
    }

    /// Live memory count.
    #[napi]
    pub fn len(&self) -> AsyncTask<AsyncWork<u32>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let n = state.with_read(|db| Ok(db.len()))?;
            Ok(n as u32)
        })
    }

    /// Summary statistics.
    #[napi]
    pub fn stats(&self) -> AsyncTask<AsyncWork<DbStats>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let s = state.with_read(|db| db.stats())?;
            Ok(s.into())
        })
    }

    /// Return the brain's manifest / self-description records.
    #[napi]
    pub fn about(
        &self,
        visibility: Option<Vec<String>>,
    ) -> Result<AsyncTask<AsyncWork<Vec<MemoryObject>>>> {
        let vis = parse_visibility_set(visibility)?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let list = state.with_read(|db| db.about_in(vis))?;
            Ok(list.into_iter().map(Into::into).collect())
        }))
    }

    /// Decrypt and verify every live record in the database.
    #[napi]
    pub fn verify(&self) -> AsyncTask<AsyncWork<VerifyReportObj>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let report = state.with_read(|db| db.verify_report())?;
            Ok(report.into())
        })
    }

    /// Compact the `.mnemo` file (reclaiming deleted records and old snapshots)
    /// and cleanly reopen the handle.
    #[napi]
    pub fn compact(&self) -> AsyncTask<AsyncWork<CompactReportObj>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let report = compact_handle_slot(&mut guard)?;
            Ok(report.into())
        })
    }

    /// List restorable snapshots, oldest first.
    #[napi]
    pub fn snapshots(&self) -> AsyncTask<AsyncWork<Vec<SnapshotObject>>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let snaps = state.with_read(|db| Ok(db.snapshots()))?;
            Ok(snaps.into_iter().map(Into::into).collect())
        })
    }

    /// Restore the database to transaction `txnId` (point-in-time recovery).
    #[napi]
    pub fn restore(&self, txn_id: i64) -> Result<AsyncTask<AsyncWork<SnapshotObject>>> {
        if txn_id < 0 {
            return Err(invalid_err("txnId must be non-negative"));
        }
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let snap = state.with_write(|db| db.restore_to(txn_id as u64))?;
            Ok(snap.into())
        }))
    }

    /// Alias for [`JsMnemo::restore`] for preview API compatibility.
    #[napi]
    pub fn restore_to(&self, txn_id: i64) -> Result<AsyncTask<AsyncWork<SnapshotObject>>> {
        self.restore(txn_id)
    }

    // =====================================================================
    // Decision Provenance (v0.26.0)
    // =====================================================================

    /// Promote a live `[Unconfirmed]` or `[Hypothesis]` record (by ULID or live
    /// key) to a confirmed `[Fact]`, optionally attaching artifact refs.
    #[napi]
    pub fn confirm(
        &self,
        id_or_key: String,
        opts: Option<ConfirmOptions>,
    ) -> Result<AsyncTask<AsyncWork<MemoryObject>>> {
        let opts = opts.unwrap_or_default();
        let via = opts.confirmed_via.unwrap_or_else(|| "cli".to_string());
        let mut co = ConfirmOpts::via(via);
        if let Some(refs) = opts.refs {
            co = co.refs(refs);
        }
        if let Some(by) = opts.confirmed_by {
            co = co.by(by);
        }
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let mem = state.with_write(|db| db.confirm_memory(&id_or_key, co))?;
            Ok(mem.into())
        }))
    }

    /// Answer "why" for a file ref, git ref, key, ULID, or natural-language
    /// question. Enforces `VisibilitySet::DEFAULT`, the strict `[Unknown]` gate,
    /// and secret/home-path redaction.
    #[napi]
    pub fn why(
        &self,
        target: String,
        opts: Option<WhyOptionsObj>,
    ) -> Result<AsyncTask<AsyncWork<WhyReportObj>>> {
        let opts = opts.unwrap_or_default();
        let budget = opts
            .budget_bytes
            .map(|b| b as usize)
            .unwrap_or(DEFAULT_WHY_BUDGET_BYTES);
        let mut w = WhyOptions::new(target).budget(budget);
        if let Some(ts) = opts.as_of {
            w = w.as_of(ts);
        }
        if let Some(between) = opts.between {
            let (a, b) = mnemo_engine::parse_between(&between).map_err(to_napi)?;
            w = w.between(a, b);
        }
        if let Some(dir) = opts.workdir {
            w = w.workdir(PathBuf::from(dir));
        }
        if let Some(aid) = opts.agent_id {
            w = w.agent_id(aid);
        }
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let report = state.with_read(|db| db.why(&w))?;
            Ok(WhyReportObj::from_report(report, budget))
        }))
    }

    /// Generate a strictly read-only, privacy-safe decision brief
    /// (`VisibilitySet::DEFAULT`, excludes `private` records and raw turns,
    /// redacts secrets and OS home paths).
    #[napi]
    pub fn brief(
        &self,
        opts: Option<BriefOptionsObj>,
    ) -> Result<AsyncTask<AsyncWork<BriefReportObj>>> {
        let opts = opts.unwrap_or_default();
        let budget = opts
            .budget_bytes
            .map(|b| b as usize)
            .unwrap_or(DEFAULT_BRIEF_BUDGET_BYTES);
        let mut b = BriefOptions::default().budget(budget);
        if let Some(since) = opts.since {
            b = b.since(since);
        }
        if let Some(pfx) = opts.ref_prefix {
            b = b.ref_prefix(pfx);
        }
        if let Some(pr) = opts.pr {
            b = b.pr(pr);
        }
        if let Some(dir) = opts.workdir {
            b = b.workdir(PathBuf::from(dir));
        }
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let report = state.with_read(|db| db.brief(&b))?;
            Ok(BriefReportObj::from_report(report, budget))
        }))
    }

    /// Project the brain deterministically into 5 interlinked, timestamp-free,
    /// Obsidian- and GitHub-compatible Markdown wiki files (`index.md`,
    /// `decisions.md`, `dead-ends.md`, `invariants.md`, `hypotheses.md`).
    ///
    /// Strictly read-only (`VisibilitySet::DEFAULT`, omitting `private`
    /// records and unverified `SECURITY` findings, redacting secrets/PII).
    #[napi]
    pub fn render_wiki(&self) -> Result<AsyncTask<AsyncWork<WikiRenderResultObj>>> {
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let res = state.with_read(mnemo_engine::render_wiki)?;
            Ok(WikiRenderResultObj::from(res))
        }))
    }

    // =====================================================================
    // Threads
    // =====================================================================

    /// Append turns into `threadId` idempotently (embedding via registered
    /// embedder unless `vectors` are provided explicitly).
    #[napi]
    pub fn thread_append(
        &self,
        thread_id: String,
        turns: Vec<ThreadTurnInput>,
        vectors: Option<Vec<VectorInput>>,
    ) -> Result<AsyncTask<AsyncWork<IngestReportObj>>> {
        let engine_turns: Vec<mnemo_engine::ThreadTurn> = turns
            .into_iter()
            .map(ThreadTurnInput::into_engine)
            .collect();
        let explicit_vecs: Option<Vec<Vec<f32>>> =
            vectors.map(|list| list.into_iter().map(extract_vector).collect());
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            if let Some(vecs) = explicit_vecs {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                let rep = state.with_write(|db| {
                    db.ingest_thread_with_vectors(&thread_id, &engine_turns, &vecs)
                })?;
                return Ok(rep.into());
            }

            // Plan texts and embed outside the mutex so JS callbacks never contend with it.
            let (texts, emb) = {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                let emb = state.embedder_arc();
                let texts =
                    state.with_read(|db| db.ingest_thread_texts(&thread_id, &engine_turns))?;
                (texts, emb)
            };

            let vecs = if texts.is_empty() {
                Vec::new()
            } else {
                let embedder = emb.ok_or_else(|| {
                    invalid_err(
                        "threadAppend requires setEmbedder(...), useBuiltinEmbedder(), or explicit vectors",
                    )
                })?;
                let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
                embedder.embed(&refs).map_err(to_napi)?
            };

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let rep = state
                .with_write(|db| db.ingest_thread_with_vectors(&thread_id, &engine_turns, &vecs))?;
            Ok(rep.into())
        }))
    }

    /// List archived threads ordered by most recent turn.
    #[napi]
    pub fn thread_list(&self, limit: Option<u32>) -> AsyncTask<AsyncWork<Vec<ThreadSummaryObj>>> {
        let inner = Arc::clone(&self.inner);
        let lim = limit.map(|n| n as usize);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let list = state.with_read(|db| db.thread_list(lim))?;
            Ok(list.into_iter().map(Into::into).collect())
        })
    }

    /// Search archived threads (L1/L2 thread foraging).
    #[napi]
    pub fn thread_search(
        &self,
        query: String,
        opts: Option<ThreadSearchOptions>,
    ) -> Result<AsyncTask<AsyncWork<Vec<ThreadSearchHitObj>>>> {
        let opts = opts.unwrap_or_default();
        let vis = parse_visibility_set(opts.visibility)?;
        let explicit_vec = extract_opt_vector(opts.vector);
        let mut req = ThreadSearchRequest::new(query).visibility(vis);
        if let Some(tid) = opts.thread_id {
            req = req.thread(tid);
        }
        if let Some(k) = opts.top_k {
            req = req.top_k(k as usize);
        }
        if let Some(mb) = opts.max_bytes {
            req = req.max_bytes(mb as usize);
        }
        if let Some(ct) = opts.context_turns {
            req = req.context_turns(ct as usize);
        }
        if let Some(v) = explicit_vec {
            req = req.with_vector(v);
        }
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let hits = state.with_read(|db| db.thread_search(&req))?;
            Ok(hits.into_iter().map(Into::into).collect())
        }))
    }

    /// Read ordered turns from a thread within `[fromSeq, toSeq]` and `maxBytes`.
    #[napi]
    pub fn thread_read(
        &self,
        thread_id: String,
        opts: Option<ThreadReadOptions>,
    ) -> AsyncTask<AsyncWork<ThreadReadResultObj>> {
        let opts = opts.unwrap_or_default();
        let from_seq = opts.from_seq.map(u64::from);
        let to_seq = opts.to_seq.map(u64::from);
        let max_bytes = opts.max_bytes.unwrap_or(8192) as usize;
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let res =
                state.with_read(|db| db.thread_read(&thread_id, from_seq, to_seq, max_bytes))?;
            Ok(res.into())
        })
    }

    // =====================================================================
    // Essence
    // =====================================================================

    /// Render the working essence for a thread or the project (`project: true`).
    #[napi]
    pub fn essence_render(
        &self,
        opts: Option<EssenceRenderOptions>,
    ) -> Result<AsyncTask<AsyncWork<String>>> {
        let opts = opts.unwrap_or_default();
        let scope = parse_essence_scope(opts.thread, opts.project)?;
        let max_bytes = opts
            .max_bytes
            .map(|b| b as usize)
            .unwrap_or(ESSENCE_DEFAULT_RENDER_BYTES);
        let with_ids = opts.with_ids.unwrap_or(false);
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            state.with_read(|db| {
                if with_ids {
                    db.essence_with_ids(scope, max_bytes)
                } else {
                    db.essence(scope, max_bytes)
                }
            })
        }))
    }

    /// Add an essence item to `state`, `decisions`, `open`, `next`, or `timeline`.
    #[napi]
    pub fn essence_add(&self, opts: EssenceAddOptions) -> Result<AsyncTask<AsyncWork<String>>> {
        let section = parse_essence_section(&opts.section)?;
        let scope = parse_essence_scope(opts.thread, opts.project)?;
        let explicit_vec = extract_opt_vector(opts.vector);
        let text = opts.text;
        let refs = opts.refs;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let vec = match explicit_vec {
                Some(v) => Some(v),
                None => {
                    let emb = {
                        let guard = inner.lock().map_err(|_| poisoned_err())?;
                        let state = guard.as_ref().ok_or_else(|| closed_err("Mnemo"))?;
                        state.embedder_arc()
                    };
                    if let Some(e) = emb {
                        let mut vs = e.embed(&[text.as_str()]).map_err(to_napi)?;
                        vs.pop()
                    } else {
                        None
                    }
                }
            };

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let id = state.with_write(|db| match (section, vec) {
                (EssenceSection::Timeline, Some(v)) => {
                    db.essence_append_timeline_with_vector(scope, &text, refs, v)
                }
                (EssenceSection::Timeline, None) => db.essence_append_timeline(scope, &text, refs),
                (sec, Some(v)) => db.essence_add_with_vector(scope, sec, &text, refs, v),
                (sec, None) => db.essence_add(scope, sec, &text, refs),
            })?;
            Ok(id.to_string())
        }))
    }

    /// Update an existing essence item's text / refs by ULID.
    #[napi]
    pub fn essence_update(
        &self,
        id: String,
        opts: EssenceUpdateOptions,
    ) -> Result<AsyncTask<AsyncWork<String>>> {
        let uid = parse_ulid(&id)?;
        let text = opts
            .text
            .ok_or_else(|| invalid_err("essenceUpdate requires non-empty opts.text"))?;
        let refs = opts.refs;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let outcome = state.with_write(|db| db.essence_update(&uid, &text, refs))?;
            Ok(write_outcome_str(outcome))
        }))
    }

    /// Resolve an open essence item by ULID.
    #[napi]
    pub fn essence_resolve(&self, id: String) -> Result<AsyncTask<AsyncWork<String>>> {
        let uid = parse_ulid(&id)?;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let outcome = state.with_write(|db| db.essence_resolve(&uid))?;
            Ok(write_outcome_str(outcome))
        }))
    }

    // =====================================================================
    // Result Cache (exact + semantic)
    // =====================================================================

    /// Put an exact-key entry into the encrypted result cache.
    #[napi]
    pub fn cache_put(
        &self,
        namespace: String,
        key: String,
        value: BytesOrString,
        opts: Option<CachePutOptions>,
    ) -> Result<AsyncTask<AsyncWork<()>>> {
        let bytes = extract_bytes(value);
        let opts = opts.unwrap_or_default();
        let ttl_secs = match opts.ttl_secs {
            Some(t) if t < 0 => return Err(invalid_err("ttlSecs must be non-negative")),
            Some(t) => Some(t as u64),
            None => None,
        };
        let put_opts = CachePutOpts {
            content_type: opts.content_type.unwrap_or_else(|| "text".to_string()),
            ttl_secs,
            cost_hint_ms: opts.cost_hint_ms,
        };
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            state.with_write(|db| db.cache_put(&namespace, &key, &bytes, put_opts))
        }))
    }

    /// Look up an exact-key entry in the encrypted result cache.
    #[napi]
    pub fn cache_get(
        &self,
        namespace: String,
        key: String,
    ) -> AsyncTask<AsyncWork<Option<CacheValueObj>>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let res = state.with_read(|db| db.cache_get(&namespace, &key))?;
            Ok(res.map(|c| CacheValueObj {
                value: Buffer::from(c.value),
                content_type: c.content_type,
                created_at: c.created_at,
                accessed_at: c.accessed_at,
                access_count: c.access_count,
                ttl_secs: c.ttl_secs.map(|v| v as i64),
                similarity: None,
            }))
        })
    }

    /// Put a semantic-cache entry indexed by `vector` and `opts.model`.
    #[napi]
    pub fn cache_put_semantic(
        &self,
        namespace: String,
        key: String,
        vector: VectorInput,
        value: BytesOrString,
        opts: SemanticCachePutOptions,
    ) -> Result<AsyncTask<AsyncWork<()>>> {
        let vec = extract_vector(vector);
        let bytes = extract_bytes(value);
        let ttl_secs = match opts.ttl_secs {
            Some(t) if t < 0 => return Err(invalid_err("ttlSecs must be non-negative")),
            Some(t) => Some(t as u64),
            None => None,
        };
        let mut sem_opts = SemanticCachePutOpts::new(opts.model);
        if let Some(ct) = opts.content_type {
            sem_opts.content_type = ct;
        }
        sem_opts.ttl_secs = ttl_secs;
        sem_opts.cost_hint_ms = opts.cost_hint_ms;
        let inner = Arc::clone(&self.inner);
        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            state.with_write(|db| db.cache_put_semantic(&namespace, &key, vec, &bytes, sem_opts))
        }))
    }

    /// Look up the best semantic-cache hit in `namespace` matching `opts.model`
    /// with cosine similarity `>= opts.threshold` (default `0.97`).
    #[napi]
    pub fn cache_get_semantic(
        &self,
        namespace: String,
        query_vector: VectorInput,
        opts: SemanticCacheGetOptions,
    ) -> AsyncTask<AsyncWork<Option<CacheValueObj>>> {
        let qvec = extract_vector(query_vector);
        let threshold = opts
            .threshold
            .map(|t| t as f32)
            .unwrap_or(DEFAULT_SEMANTIC_THRESHOLD);
        let model = opts.model;
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let res = state
                .with_read(|db| db.cache_get_semantic(&namespace, &qvec, threshold, &model))?;
            Ok(res.map(|(c, sim)| CacheValueObj {
                value: Buffer::from(c.value),
                content_type: c.content_type,
                created_at: c.created_at,
                accessed_at: c.accessed_at,
                access_count: c.access_count,
                ttl_secs: c.ttl_secs.map(|v| v as i64),
                similarity: Some(f64::from(sim)),
            }))
        })
    }

    /// Result-cache statistics (all namespaces or one specific `namespace`).
    #[napi]
    pub fn cache_stats(&self, namespace: Option<String>) -> AsyncTask<AsyncWork<CacheStatsObj>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let st = state.with_read(|db| Ok(db.cache_stats(namespace.as_deref())))?;
            Ok(st.into())
        })
    }

    // =====================================================================
    // Lifecycle & Synchronous Escape Hatches
    // =====================================================================

    /// Atomically commit a batch of facts, essence ops, and thread turns in
    /// one WAL flush (v0.28.0: supports provenance, `eventId` strict replay
    /// idempotency, `commitMessage`, and `dryRun`).
    #[napi]
    pub fn commit_deltas(
        &self,
        batch: CommitBatchInput,
    ) -> Result<AsyncTask<AsyncWork<CommitReportObj>>> {
        let mut parsed = parse_commit_batch_input(batch)?;
        let is_dry_run = parsed.dry_run;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            // RB-028.1 + RB-028.3:
            // 1. Read active policy & registered embedder (and planned turn texts
            //    when archiving turns on live runs) under a brief lock.
            // 2. Enforce policy.privacy text reject/redact BEFORE calling JS
            //    embedder so raw PII/secrets never leave the process.
            // 3. Pre-embed text-only facts, essence_ops (Add/AppendTimeline),
            //    and turns OUTSIDE `inner.lock()` into separate vector arrays
            //    (NEVER mutating `parsed.facts[i].memory.vector` before Step 1
            //    so `canonical_commit_digest` is 100% invariant across CLI, MCP,
            //    Python, Node dryRun:true, Node dryRun:false, and SharedMnemo!).
            let (policy, emb) = {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                let pol = state.with_read(|db| db.privacy_policy())?;
                let emb = state.embedder_arc();
                (pol, emb)
            };

            if policy.has_text_rules() {
                if let Some(ref msg) = parsed.commit_message {
                    let t = msg.trim();
                    if !t.is_empty() {
                        let out = policy.evaluate_text(t);
                        if !out.rejected_classes.is_empty() {
                            return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                                &out.rejected_classes,
                            )));
                        }
                        if out.redacted_count > 0 {
                            parsed.commit_message = Some(out.text);
                        }
                    }
                }
                for f in &mut parsed.facts {
                    let out = policy.evaluate_text(&f.memory.content);
                    if !out.rejected_classes.is_empty() {
                        return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                            &out.rejected_classes,
                        )));
                    }
                    if out.redacted_count > 0 {
                        f.memory.content = out.text;
                    }
                    for (mk, mv) in f.memory.metadata.iter_mut() {
                        if mk.starts_with(mnemo_engine::MNEMO_META_NS) {
                            continue;
                        }
                        fn check_meta_val(
                            pol: &mnemo_engine::PrivacyPolicy,
                            v: &mut Value,
                        ) -> std::result::Result<(), Vec<&'static str>> {
                            match v {
                                Value::String(s) => {
                                    let o = pol.evaluate_text(s);
                                    if !o.rejected_classes.is_empty() {
                                        return Err(o.rejected_classes);
                                    }
                                    if o.redacted_count > 0 {
                                        *s = o.text;
                                    }
                                    Ok(())
                                }
                                Value::Array(arr) => {
                                    for item in arr {
                                        check_meta_val(pol, item)?;
                                    }
                                    Ok(())
                                }
                                Value::Object(map) => {
                                    for (_, val) in map.iter_mut() {
                                        check_meta_val(pol, val)?;
                                    }
                                    Ok(())
                                }
                                _ => Ok(()),
                            }
                        }
                        if let Err(classes) = check_meta_val(&policy, mv) {
                            return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                                &classes,
                            )));
                        }
                    }
                }
                for op in &mut parsed.essence_ops {
                    if let Some(ref mut text) = op.text {
                        let out = policy.evaluate_text(text);
                        if !out.rejected_classes.is_empty() {
                            return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                                &out.rejected_classes,
                            )));
                        }
                        if out.redacted_count > 0 {
                            *text = out.text;
                        }
                    }
                }
                for t in &mut parsed.turns {
                    let out = policy.evaluate_text(&t.content);
                    if !out.rejected_classes.is_empty() {
                        return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                            &out.rejected_classes,
                        )));
                    }
                    if out.redacted_count > 0 {
                        t.content = out.text;
                    }
                }
            }

            let has_external_embedder = emb.is_some();
            let mut pre_fact_vecs: Vec<Option<Vec<f32>>> = vec![None; parsed.facts.len()];
            let mut pre_essence_vecs: Vec<Option<Vec<f32>>> = vec![None; parsed.essence_ops.len()];
            let mut pre_turn_vecs: Vec<Vec<f32>> = Vec::new();
            let mut emb_identity = None;

            if let Some(embedder) = emb {
                let needs_fact_embed: Vec<usize> = parsed
                    .facts
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| f.memory.vector.is_empty() && !f.memory.content.is_empty())
                    .map(|(i, _)| i)
                    .collect();
                let needs_essence_embed: Vec<usize> = if is_dry_run {
                    Vec::new()
                } else {
                    parsed
                        .essence_ops
                        .iter()
                        .enumerate()
                        .filter(|(_, op)| {
                            matches!(op.kind, EssenceOpKind::Add | EssenceOpKind::AppendTimeline)
                                && op.text.as_deref().is_some_and(|s| !s.is_empty())
                        })
                        .map(|(i, _)| i)
                        .collect()
                };
                let turn_texts: Vec<String> = if !is_dry_run
                    && !parsed.turns.is_empty()
                    && !matches!(parsed.turn_policy, TurnPolicy::Drop)
                {
                    if let Some(ref tid) = parsed.thread_id {
                        let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
                        state.with_read(|db| db.ingest_thread_texts(tid, &parsed.turns))?
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };

                let mut batch_texts: Vec<&str> = Vec::with_capacity(
                    needs_fact_embed.len() + needs_essence_embed.len() + turn_texts.len(),
                );
                for &i in &needs_fact_embed {
                    batch_texts.push(parsed.facts[i].memory.content.as_str());
                }
                for &i in &needs_essence_embed {
                    batch_texts.push(parsed.essence_ops[i].text.as_deref().unwrap_or(""));
                }
                for tt in &turn_texts {
                    batch_texts.push(tt.as_str());
                }

                if !batch_texts.is_empty() {
                    let eid = embedder.identity();
                    let all_vecs = embedder.embed(&batch_texts).map_err(to_napi)?;
                    if all_vecs.len() != batch_texts.len() {
                        return Err(invalid_err(format!(
                            "embedder returned {} vectors for {} texts",
                            all_vecs.len(),
                            batch_texts.len()
                        )));
                    }
                    let mut it = all_vecs.into_iter();
                    for idx in needs_fact_embed {
                        pre_fact_vecs[idx] = Some(it.next().expect("checked length"));
                    }
                    for idx in needs_essence_embed {
                        pre_essence_vecs[idx] = Some(it.next().expect("checked length"));
                    }
                    pre_turn_vecs = it.collect();
                    emb_identity = Some(eid);
                }
            }

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let report = if is_dry_run {
                state.with_read(|db| {
                    db.commit_deltas_with_preembedded(
                        parsed,
                        pre_fact_vecs,
                        pre_essence_vecs,
                        pre_turn_vecs,
                        has_external_embedder,
                    )
                })?
            } else {
                state.with_write(|db| {
                    if let Some(ref eid) = emb_identity {
                        db.ensure_embedder_identity(eid)?;
                    }
                    db.commit_deltas_with_preembedded(
                        parsed,
                        pre_fact_vecs,
                        pre_essence_vecs,
                        pre_turn_vecs,
                        has_external_embedder,
                    )
                })?
            };
            Ok(report.into())
        }))
    }

    /// Return all live pinned invariants in deterministic `(pinScope, key, id)`
    /// order (v0.28.0). Never ranks out by similarity and never silently
    /// truncates: throws `InvalidArgumentError` on overflow unless `unlimited: true`.
    #[napi]
    pub fn pinned(
        &self,
        opts: Option<PinnedOptions>,
    ) -> Result<AsyncTask<AsyncWork<PinnedReportObj>>> {
        let opts = opts.unwrap_or_default();
        let vis = parse_visibility_set(opts.visibility)?;
        let scope = opts.scope;
        let budget_bytes = opts.budget_bytes.map(|b| b as usize);
        let unlimited = opts.unlimited.unwrap_or(false);
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let report = state.with_read(|db| {
                db.pinned_memories(scope.as_deref(), budget_bytes, unlimited, vis)
            })?;
            Ok(report.into())
        }))
    }

    /// Inspect the active inside-brain privacy policy (v0.28.0, strictly read-only).
    #[napi]
    pub fn policy(&self) -> AsyncTask<AsyncWork<PolicyInspectionObj>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
            let (policy, merge_conflict) = state.with_read(|db| db.privacy_policy_report())?;
            Ok(PolicyInspectionObj {
                policy: policy.into(),
                merge_conflict,
            })
        })
    }

    /// Flush (exclusive handles) and release the file lock asynchronously.
    /// Idempotent; subsequent calls reject with `ClosedError`.
    #[napi]
    pub fn close(&self) -> AsyncTask<AsyncWork<()>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let taken = {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                guard.take()
            };
            match taken {
                Some(state) => state.close(),
                None => Ok(()),
            }
        })
    }

    /// Synchronous close helper (used by `Symbol.dispose`). Idempotent.
    #[napi]
    pub fn close_sync(&self) -> Result<()> {
        let taken = {
            let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
            guard.take()
        };
        match taken {
            Some(state) => state.close(),
            None => Ok(()),
        }
    }

    /// Synchronous vector recall escape hatch for small scripts.
    #[napi]
    pub fn recall_sync(
        &self,
        vector: VectorInput,
        opts: Option<RecallOptions>,
    ) -> Result<Vec<RecallHit>> {
        let vec = extract_vector(vector);
        let (req, _, _) = build_recall_request(vec, opts.unwrap_or_default())?;
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
        let hits = state.with_read(|db| db.recall(&req))?;
        Ok(hits.into_iter().map(Into::into).collect())
    }

    /// Synchronous get-by-ULID escape hatch for small scripts.
    #[napi]
    pub fn get_sync(&self, id: String) -> Result<MemoryObject> {
        let uid = parse_ulid(&id)?;
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
        let m = state.with_read(|db| db.get(&uid))?;
        Ok(m.into())
    }

    /// Synchronous exact-key cache lookup escape hatch for small scripts.
    #[napi]
    pub fn cache_get_sync(&self, namespace: String, key: String) -> Result<Option<CacheValueObj>> {
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let state = guard.as_mut().ok_or_else(|| closed_err("Mnemo"))?;
        let res = state.with_read(|db| db.cache_get(&namespace, &key))?;
        Ok(res.map(|c| CacheValueObj {
            value: Buffer::from(c.value),
            content_type: c.content_type,
            created_at: c.created_at,
            accessed_at: c.accessed_at,
            access_count: c.access_count,
            ttl_secs: c.ttl_secs.map(|v| v as i64),
            similarity: None,
        }))
    }
}
