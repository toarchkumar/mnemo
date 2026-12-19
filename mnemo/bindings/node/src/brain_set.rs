//! NAPI-RS v3 `BrainSet` class — v0.25.0 session-side multi-brain federation.
//!
//! All heavy/I/O methods (`open`, `attach`, `useBuiltinEmbedder`, `recall`,
//! `recallText`, `rememberText`, `why`, `status`, `close`) run on libuv's
//! thread pool via [`AsyncWork`] and serialize safely through
//! `Arc<Mutex<Option<BrainSetState>>>`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use mnemo_engine::{
    classify_memory, AttachMode, AttachSpec, AttachedStatus, BrainSet, Embedder, EmbedderIdentity,
    FederatedRecallRequest, Memory, Mnemo, RecallRequest, SharedOptions, WhyOptions,
    DEFAULT_WHY_BUDGET_BYTES, MNEMO_META_KEY, MNEMO_META_REFS, PRIMARY_ALIAS,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::Value;

use crate::embedder::JsEmbedder;
use crate::error::{closed_err, invalid_err, poisoned_err, to_napi, AsyncWork};
use crate::handle::resolve_secret;
use crate::types::{
    apply_memory_opts, build_inline_confirm_opts, build_shared_options, confirm_keyed_if_needed,
    extract_opt_vector, extract_vector, parse_filter, parse_memory_type, parse_visibility_set,
    write_outcome_str, AttachOptions, BrainRecallStatusObj, BrainSetOpenOptions,
    BrainSetRememberOptions, BrainSetStatusObj, BrainStatusObj, EmbedderIdentityInput,
    FederatedHitObj, FederatedRecallOptions, FederatedRecallResultObj, KeyedWriteResult,
    SecretMaterial, VectorInput, WhyOptionsObj, WhyReportObj,
};

struct BrainSetState {
    set: BrainSet,
    embedder: Option<Arc<dyn Embedder>>,
    shared_opts: SharedOptions,
}

fn open_brain_set_state(
    primary_path: Option<String>,
    explicit_secret: Option<SecretMaterial>,
    shared_opts: SharedOptions,
) -> Result<BrainSetState> {
    let primary = match primary_path {
        Some(p) if !p.trim().is_empty() => {
            let expanded = mnemo_engine::brain_set::expand_tilde(&p).map_err(to_napi)?;
            let sec = resolve_secret(expanded.as_path(), explicit_secret).map_err(to_napi)?;
            let sh = match &sec {
                SecretMaterial::Passphrase(pp) => {
                    Mnemo::open_shared(expanded.as_path(), pp.as_str(), shared_opts.clone())
                }
                SecretMaterial::Key(k) => {
                    Mnemo::open_shared_with_key(expanded.as_path(), k, shared_opts.clone())
                }
            }
            .map_err(to_napi)?;
            Some(sh)
        }
        _ => None,
    };
    let mut set = BrainSet::new(primary).map_err(to_napi)?;
    set.set_workspace_root(mnemo_engine::detect_workspace_root_from_cwd());
    Ok(BrainSetState {
        set,
        embedder: None,
        shared_opts,
    })
}

fn extract_brain_set_open_args(
    opts: Option<BrainSetOpenOptions>,
) -> Result<(Option<SecretMaterial>, SharedOptions)> {
    let opts = opts.unwrap_or_default();
    if opts.passphrase.is_some() && opts.key.is_some() {
        return Err(invalid_err("pass either passphrase or key, not both"));
    }
    let secret = if let Some(k) = opts.key {
        Some(SecretMaterial::from_key_bytes(k.as_ref())?)
    } else {
        opts.passphrase.map(SecretMaterial::from_passphrase)
    };
    let shared_opts = build_shared_options(opts.allow_network_fs, opts.lock_timeout_ms);
    Ok((secret, shared_opts))
}

fn convert_federated_result(res: mnemo_engine::FederatedRecallResult) -> FederatedRecallResultObj {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let hits = res
        .hits
        .into_iter()
        .map(|h| {
            let ep = classify_memory(&h.hit.memory, now, &[]);
            let key = h
                .hit
                .memory
                .metadata
                .get(MNEMO_META_KEY)
                .and_then(Value::as_str)
                .map(String::from);
            let refs = h
                .hit
                .memory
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
            let meta_obj: serde_json::Map<String, Value> =
                h.hit.memory.metadata.into_iter().collect();
            FederatedHitObj {
                id: h.hit.memory.id.to_string(),
                content: h.hit.memory.content,
                memory_type: h.hit.memory.memory_type.as_str().to_string(),
                score: f64::from(h.hit.score),
                similarity: f64::from(h.hit.similarity),
                importance: f64::from(h.hit.memory.importance),
                agent: h.hit.memory.agent_id,
                created_at: h.hit.memory.created_at,
                key,
                epistemic: ep.label().to_string(),
                badge: ep.badge(),
                refs,
                metadata: Value::Object(meta_obj),
                brain: h.brain,
                brain_mode: h.mode.as_str().to_string(),
                lexical_fallback: h.lexical_fallback,
            }
        })
        .collect();

    let brains = res
        .brains
        .into_iter()
        .map(|b| BrainRecallStatusObj {
            alias: b.alias,
            mode: b.mode.as_str().to_string(),
            healthy: b.healthy,
            hit_count: b.hit_count as u32,
            degraded_lexical: b.degraded_lexical,
            degraded_reason: b.degraded_reason,
        })
        .collect();

    FederatedRecallResultObj {
        hits,
        truncated: res.truncated,
        brains,
    }
}

/// Session-side multi-brain federation (`BrainSet`): an optional primary
/// `.mnemo` brain plus zero or more independently locked attached brains
/// (`'ro'` by default, `'rw'` explicit opt-in).
#[napi(js_name = "BrainSet")]
pub struct JsBrainSet {
    inner: Arc<Mutex<Option<BrainSetState>>>,
}

#[napi]
impl JsBrainSet {
    /// Synchronously construct a `BrainSet` (for simple scripts; prefer
    /// `await BrainSet.open(...)` in servers so Argon2id KDF runs off the
    /// Node.js event loop).
    #[napi(constructor)]
    pub fn new(primary_path: Option<String>, opts: Option<BrainSetOpenOptions>) -> Result<Self> {
        let (secret, shared_opts) = extract_brain_set_open_args(opts)?;
        let state = open_brain_set_state(primary_path, secret, shared_opts)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(Some(state))),
        })
    }

    /// Asynchronously open a `BrainSet` on libuv's thread pool.
    #[napi]
    pub fn open(
        primary_path: Option<String>,
        opts: Option<BrainSetOpenOptions>,
    ) -> Result<AsyncTask<AsyncWork<JsBrainSet>>> {
        let (secret, shared_opts) = extract_brain_set_open_args(opts)?;
        Ok(AsyncWork::spawn(move || {
            let state = open_brain_set_state(primary_path, secret, shared_opts)?;
            Ok(JsBrainSet {
                inner: Arc::new(Mutex::new(Some(state))),
            })
        }))
    }

    /// Register the built-in Candle embedder on this `BrainSet` (async on libuv).
    #[napi]
    pub fn use_builtin_embedder(&self) -> AsyncTask<AsyncWork<()>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            #[cfg(feature = "embed-candle")]
            {
                let emb: Arc<dyn Embedder> = Arc::new(
                    mnemo_engine::BuiltinEmbedder::load_or_install(&mut |_| {}).map_err(to_napi)?,
                );
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
                state.set.set_embedder(Arc::clone(&emb));
                state.embedder = Some(emb);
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

    /// Register a custom JS embedder callback (sync or async) on this `BrainSet`.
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
        let eid = EmbedderIdentity {
            name: identity.name,
            dimensions: identity.dimensions as usize,
            normalize: identity.normalize.unwrap_or(true),
            query_convention,
        };
        let emb: Arc<dyn Embedder> = Arc::new(JsEmbedder::new(callback, query_callback, eid)?);
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
        state.set.set_embedder(Arc::clone(&emb));
        state.embedder = Some(emb);
        Ok(())
    }

    /// Attach an extra `.mnemo` brain under `alias` (`mode: 'ro'` default or `'rw'`).
    #[napi]
    pub fn attach(
        &self,
        alias: String,
        path: String,
        opts: Option<AttachOptions>,
    ) -> Result<AsyncTask<AsyncWork<()>>> {
        let opts = opts.unwrap_or_default();
        if opts.passphrase.is_some() && opts.key.is_some() {
            return Err(invalid_err(
                "attach: pass either passphrase or key, not both",
            ));
        }
        let attach_mode = match opts.mode.as_deref().unwrap_or("ro") {
            "ro" => AttachMode::ReadOnly,
            "rw" => AttachMode::ReadWrite,
            other => {
                return Err(invalid_err(format!(
                    "invalid attach mode '{other}' (expected 'ro' or 'rw')"
                )))
            }
        };
        let secret = if let Some(k) = opts.key {
            Some(SecretMaterial::from_key_bytes(k.as_ref())?)
        } else {
            opts.passphrase.map(SecretMaterial::from_passphrase)
        };
        let spec = AttachSpec::new(alias, path, attach_mode).map_err(to_napi)?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
            let shared_opts = state.shared_opts.clone();
            state
                .set
                .attach_with_resolver(
                    spec,
                    |p| resolve_secret(p, secret.clone()).map(|s| s.to_engine_secret()),
                    shared_opts,
                )
                .map_err(to_napi)?;
            Ok(())
        }))
    }

    /// Run calibrated embed-once federated recall by text across primary +
    /// healthy attached brains (falling back to bounded BM25 when no embedder
    /// is registered or an attached brain uses a different embedder).
    #[napi]
    pub fn recall_text(
        &self,
        query: String,
        opts: Option<FederatedRecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<FederatedRecallResultObj>>> {
        let opts = opts.unwrap_or_default();
        let vis = parse_visibility_set(opts.visibility)?;
        let memory_types = match opts.memory_types {
            Some(list) => {
                let mut out = Vec::with_capacity(list.len());
                for t in &list {
                    out.push(parse_memory_type(t)?);
                }
                Some(out)
            }
            None => None,
        };
        let filter = match opts.filter {
            Some(v) => Some(parse_filter(v)?),
            None => None,
        };
        let top_k = opts.top_k.unwrap_or(10) as usize;
        let max_bytes = opts.max_bytes.map(|b| b as usize);
        let brain = opts.brain;
        let agent_id = opts.agent_id;
        let keywords = opts.keywords;
        let confirmed_only = opts.confirmed_only.unwrap_or(false);
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
            let has_embedder = state.embedder.is_some();

            let mut req = RecallRequest::new(Vec::new())
                .visibility(vis)
                .text(&query)
                .top_k(top_k)
                .track_access(false);
            if confirmed_only {
                req = req.confirmed_only(true);
            }
            if let Some(k) = keywords {
                req = req.keywords(k);
            } else if !has_embedder {
                req = req.keywords(&query);
            }
            if let Some(types) = memory_types {
                req = req.types(types);
            }
            if let Some(a) = agent_id {
                req = req.agent(a);
            }
            if let Some(f) = filter {
                req = req.filter(f);
            }
            if let Some(b) = max_bytes {
                req = req.max_bytes(b);
            }
            let mut fed_req = FederatedRecallRequest::new(req);
            if let Some(b) = brain {
                fed_req = fed_req.brain(b);
            }
            let res = state.set.recall(&fed_req).map_err(to_napi)?;
            Ok(convert_federated_result(res))
        }))
    }

    /// Run federated recall using an explicit query vector (`Float32Array | number[]`).
    #[napi]
    pub fn recall(
        &self,
        vector: VectorInput,
        opts: Option<FederatedRecallOptions>,
    ) -> Result<AsyncTask<AsyncWork<FederatedRecallResultObj>>> {
        let vec = extract_vector(vector);
        let opts = opts.unwrap_or_default();
        let vis = parse_visibility_set(opts.visibility)?;
        let memory_types = match opts.memory_types {
            Some(list) => {
                let mut out = Vec::with_capacity(list.len());
                for t in &list {
                    out.push(parse_memory_type(t)?);
                }
                Some(out)
            }
            None => None,
        };
        let filter = match opts.filter {
            Some(v) => Some(parse_filter(v)?),
            None => None,
        };
        let top_k = opts.top_k.unwrap_or(10) as usize;
        let max_bytes = opts.max_bytes.map(|b| b as usize);
        let brain = opts.brain;
        let agent_id = opts.agent_id;
        let keywords = opts.keywords;
        let confirmed_only = opts.confirmed_only.unwrap_or(false);
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;

            let mut req = RecallRequest::new(vec)
                .visibility(vis)
                .top_k(top_k)
                .track_access(false);
            if confirmed_only {
                req = req.confirmed_only(true);
            }
            if let Some(k) = keywords {
                req = req.keywords(k);
            }
            if let Some(types) = memory_types {
                req = req.types(types);
            }
            if let Some(a) = agent_id {
                req = req.agent(a);
            }
            if let Some(f) = filter {
                req = req.filter(f);
            }
            if let Some(b) = max_bytes {
                req = req.max_bytes(b);
            }
            let mut fed_req = FederatedRecallRequest::new(req);
            if let Some(b) = brain {
                fed_req = fed_req.brain(b);
            }
            let res = state.set.recall(&fed_req).map_err(to_napi)?;
            Ok(convert_federated_result(res))
        }))
    }

    /// Store a memory strictly in one brain: `brain` omitted or `'primary'`
    /// writes to primary; an explicit alias writes ONLY to that `:rw` attached
    /// brain (refusing `:ro` with `ReadOnlyError` and never falling back).
    #[napi]
    pub fn remember_text(
        &self,
        text: String,
        opts: Option<BrainSetRememberOptions>,
    ) -> Result<AsyncTask<AsyncWork<KeyedWriteResult>>> {
        let opts = opts.unwrap_or_default();
        let mt = parse_memory_type(opts.memory_type.as_deref().unwrap_or("semantic"))?;
        let explicit_vec = extract_opt_vector(opts.vector);
        let brain = opts.brain;
        let key = opts.key;
        let confirm_opts = build_inline_confirm_opts(opts.confirm, opts.confirmed_by);
        let base_mem = apply_memory_opts(
            Memory::new(text.clone(), mt, Vec::new()),
            opts.importance,
            opts.agent_id,
            opts.session_id,
            opts.ttl_secs,
            opts.shared,
            opts.metadata,
            opts.visibility,
            None,
            None,
            opts.refs,
            opts.links,
            opts.epistemic,
            opts.confirm,
            opts.pinned,
            opts.pin_scope,
        )?;
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            // RB-028.1: compute union-strictest BrainSet write policy (primary + target)
            // and evaluate text reject/redact BEFORE calling JS embedder!
            let (effective, clean_text, emb_opt) = {
                let mut guard = inner.lock().map_err(|_| poisoned_err())?;
                let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
                let effective = state
                    .set
                    .effective_write_policy(brain.as_deref())
                    .map_err(to_napi)?;
                let clean = if effective.has_text_rules() {
                    let out = effective.evaluate_text(&text);
                    if !out.rejected_classes.is_empty() {
                        return Err(to_napi(mnemo_engine::PrivacyPolicy::format_reject_error(
                            &out.rejected_classes,
                        )));
                    }
                    out.text
                } else {
                    text
                };
                let emb = if explicit_vec.is_none() {
                    Some(state.embedder.clone().ok_or_else(|| {
                        invalid_err(
                            "rememberText requires setEmbedder(...), useBuiltinEmbedder(), or an explicit vector",
                        )
                    })?)
                } else {
                    None
                };
                (effective, clean, emb)
            };

            // Embed outside the BrainSet write lock if using a registered embedder.
            let (vec, emb_identity) = match (explicit_vec, emb_opt) {
                (Some(v), _) => (v, None),
                (None, Some(emb)) => {
                    let eid = emb.identity();
                    let mut vs = emb.embed(&[clean_text.as_str()]).map_err(to_napi)?;
                    let v = vs
                        .pop()
                        .ok_or_else(|| invalid_err("embedder returned no vector for input text"))?;
                    (v, Some(eid))
                }
                (None, None) => unreachable!(),
            };

            let mut memory = base_mem;
            memory.content = clean_text;
            memory.vector = vec;

            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
            let target = state.set.write_target(brain.as_deref()).map_err(to_napi)?;

            match key {
                None => {
                    let id = target
                        .write(|db| {
                            let mut memory = memory;
                            db.enforce_write_policy(&mut memory, Some(&effective))?;
                            if let Some(ref eid) = emb_identity {
                                db.ensure_embedder_identity(eid)?;
                            }
                            let id = db.remember_with_extra_policy(memory, &effective)?;
                            if let Some(co) = confirm_opts {
                                db.confirm_memory(&id.to_string(), co)?;
                            }
                            Ok(id)
                        })
                        .map_err(to_napi)?;
                    Ok(KeyedWriteResult {
                        id: id.to_string(),
                        outcome: "added".to_string(),
                    })
                }
                Some(k) => {
                    let (id, outcome) = target
                        .write(|db| {
                            let mut memory = memory;
                            db.enforce_write_policy(&mut memory, Some(&effective))?;
                            if let Some(ref eid) = emb_identity {
                                db.ensure_embedder_identity(eid)?;
                            }
                            let (id, outcome) =
                                db.remember_keyed_with_extra_policy(memory, &k, &effective)?;
                            if let Some(co) = confirm_opts {
                                confirm_keyed_if_needed(db, &id, outcome, co)?;
                            }
                            Ok((id, outcome))
                        })
                        .map_err(to_napi)?;
                    Ok(KeyedWriteResult {
                        id: id.to_string(),
                        outcome: write_outcome_str(outcome),
                    })
                }
            }
        }))
    }

    /// Run federated Decision Provenance (`why`) across primary + attached
    /// brains, enforcing `VisibilitySet::DEFAULT` and the `[Unknown]` gate.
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
        if let Some(b) = opts.brain {
            w = w.brain(b);
        }
        if let Some(aid) = opts.agent_id {
            w = w.agent_id(aid);
        }
        let inner = Arc::clone(&self.inner);

        Ok(AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;
            let report = state.set.why(&w).map_err(to_napi)?;
            Ok(WhyReportObj::from_report(report, budget))
        }))
    }

    /// Return health, mode, live record count, and embedder compatibility for
    /// primary and every attached brain.
    #[napi]
    pub fn status(&self) -> AsyncTask<AsyncWork<BrainSetStatusObj>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let state = guard.as_mut().ok_or_else(|| closed_err("BrainSet"))?;

            let primary = if let Some(p) = state.set.primary_mut() {
                let p_path = p.path().display().to_string();
                match p.read(|db| {
                    let stats = db.stats()?;
                    let counts = db.kind_counts()?;
                    let emb = db.embedder_identity()?;
                    Ok((
                        stats.memories.saturating_sub(counts.tombstones),
                        stats.dimensions,
                        emb.map(|e| e.name),
                    ))
                }) {
                    Ok((count, dims, emb)) => BrainStatusObj {
                        alias: PRIMARY_ALIAS.to_string(),
                        mode: "rw".to_string(),
                        path: Some(p_path),
                        bound: Some(true),
                        healthy: true,
                        degraded_reason: None,
                        embedder_compatible: Some(true),
                        count: Some(count as u32),
                        dimensions: Some(dims as u32),
                        embedder: emb,
                    },
                    Err(e) => BrainStatusObj {
                        alias: PRIMARY_ALIAS.to_string(),
                        mode: "rw".to_string(),
                        path: Some(p_path),
                        bound: Some(true),
                        healthy: false,
                        degraded_reason: Some(e.to_string()),
                        embedder_compatible: Some(false),
                        count: None,
                        dimensions: None,
                        embedder: None,
                    },
                }
            } else {
                BrainStatusObj {
                    alias: PRIMARY_ALIAS.to_string(),
                    mode: "rw".to_string(),
                    path: None,
                    bound: Some(false),
                    healthy: false,
                    degraded_reason: Some("unbound".to_string()),
                    embedder_compatible: None,
                    count: None,
                    dimensions: None,
                    embedder: None,
                }
            };

            let mut attached = Vec::new();
            for att in state.set.attached_mut() {
                let alias = att.alias().to_string();
                let path = Some(att.spec().path.display().to_string());
                let mode = att.mode().as_str().to_string();
                match att.status().clone() {
                    AttachedStatus::Healthy {
                        embedder_compatible,
                        ..
                    } => {
                        let mut st = BrainStatusObj {
                            alias,
                            mode,
                            path,
                            bound: None,
                            healthy: true,
                            degraded_reason: None,
                            embedder_compatible: Some(embedder_compatible),
                            count: None,
                            dimensions: None,
                            embedder: None,
                        };
                        if let Some(sh) = att.handle_mut() {
                            match sh.read(|db| {
                                let stats = db.stats()?;
                                let counts = db.kind_counts()?;
                                let emb = db.embedder_identity()?;
                                Ok((
                                    stats.memories.saturating_sub(counts.tombstones),
                                    stats.dimensions,
                                    emb.map(|e| e.name),
                                ))
                            }) {
                                Ok((count, dims, emb)) => {
                                    st.count = Some(count as u32);
                                    st.dimensions = Some(dims as u32);
                                    st.embedder = emb;
                                }
                                Err(e) => {
                                    st.healthy = false;
                                    st.degraded_reason = Some(e.to_string());
                                }
                            }
                        }
                        attached.push(st);
                    }
                    AttachedStatus::Degraded { reason, .. } => {
                        attached.push(BrainStatusObj {
                            alias,
                            mode,
                            path,
                            bound: None,
                            healthy: false,
                            degraded_reason: Some(reason),
                            embedder_compatible: Some(false),
                            count: None,
                            dimensions: None,
                            embedder: None,
                        });
                    }
                    _ => {
                        attached.push(BrainStatusObj {
                            alias,
                            mode,
                            path,
                            bound: None,
                            healthy: false,
                            degraded_reason: Some("unknown status".to_string()),
                            embedder_compatible: Some(false),
                            count: None,
                            dimensions: None,
                            embedder: None,
                        });
                    }
                }
            }

            Ok(BrainSetStatusObj { primary, attached })
        })
    }

    /// Release all handles held by this `BrainSet` asynchronously. Idempotent.
    #[napi]
    pub fn close(&self) -> AsyncTask<AsyncWork<()>> {
        let inner = Arc::clone(&self.inner);
        AsyncWork::spawn(move || {
            let mut guard = inner.lock().map_err(|_| poisoned_err())?;
            let _ = guard.take();
            Ok(())
        })
    }

    /// Synchronous close helper (used by `Symbol.dispose`). Idempotent.
    #[napi]
    pub fn close_sync(&self) -> Result<()> {
        let mut guard = self.inner.lock().map_err(|_| poisoned_err())?;
        let _ = guard.take();
        Ok(())
    }
}
