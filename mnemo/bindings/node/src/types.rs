//! NAPI-RS v3 data transfer objects, option bags, and value converters.

use std::time::Duration;

use mnemo_engine::{
    classify_memory, BriefReport, CacheStats, CommitBatch, CommitFactOutcome, CommitReport,
    CompactReport, ConfirmOpts, EpistemicState, EssenceOp, EssenceOpKind, EssenceScope,
    EssenceSection, Filter, IngestReport, KdfParams, KeyedMemory, Memory, MemoryType, PinnedItem,
    PinnedReport, PinnedScopeSummary, PrivacyPolicy, RecallResult, Scope, SharedOptions,
    SnapshotInfo, Stats, ThreadReadResult, ThreadSearchHit, ThreadSummary, ThreadTurn,
    TurnContextSnippet, TurnPolicy, Ulid, VerifyReport, VisibilitySet, WhyEntry, WhyOpenQuestion,
    WhyRelatedFinding, WhyRelatedTask, WhyReport, WriteOutcome, MNEMO_META_AS_OF,
    MNEMO_META_EPISTEMIC, MNEMO_META_KEY, MNEMO_META_LINKS, MNEMO_META_PINNED,
    MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_REVIEW_BY, MNEMO_META_SOURCE_THREAD,
    MNEMO_META_SOURCE_TURNS, MNEMO_META_VISIBILITY,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde_json::Value;
use zeroize::Zeroizing;

use crate::error::{invalid_err, to_napi};

/// Input vector accepted by JS callers: zero-copy `Float32Array` view or `number[]`.
pub type VectorInput = Either<Float32Array, Vec<f64>>;

/// Convert a JS `Float32Array | number[]` into `Vec<f32>`.
///
/// For `Float32Array`, copies the underlying `&[f32]` slice directly with zero
/// intermediate `f64` conversion.
pub fn extract_vector(input: VectorInput) -> Vec<f32> {
    match input {
        Either::A(f32_arr) => f32_arr.as_ref().to_vec(),
        Either::B(nums) => nums.into_iter().map(|x| x as f32).collect(),
    }
}

/// Optional vector input helper.
pub fn extract_opt_vector(input: Option<VectorInput>) -> Option<Vec<f32>> {
    input.map(extract_vector)
}

/// Zeroizing secret material — never printed in `Debug` or error messages.
#[derive(Clone)]
pub enum SecretMaterial {
    Passphrase(Zeroizing<String>),
    Key(Zeroizing<[u8; 32]>),
}

impl std::fmt::Debug for SecretMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretMaterial::Passphrase(_) => f.write_str("SecretMaterial::Passphrase(<redacted>)"),
            SecretMaterial::Key(_) => f.write_str("SecretMaterial::Key(<redacted>)"),
        }
    }
}

impl SecretMaterial {
    /// Convert to [`mnemo_engine::keys::Secret`] without exposing plaintext in errors.
    pub fn to_engine_secret(&self) -> mnemo_engine::keys::Secret {
        match self {
            SecretMaterial::Passphrase(p) => {
                mnemo_engine::keys::Secret::from_passphrase(p.as_str())
            }
            SecretMaterial::Key(k) => mnemo_engine::keys::Secret::from_key(**k),
        }
    }

    /// Construct from a 32-byte JS `Uint8Array` / `Buffer`.
    pub fn from_key_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 32 {
            return Err(invalid_err(format!(
                "key must be exactly 32 bytes (got {})",
                bytes.len()
            )));
        }
        let mut arr = Zeroizing::new([0u8; 32]);
        arr.copy_from_slice(bytes);
        Ok(SecretMaterial::Key(arr))
    }

    /// Construct from a passphrase string, immediately wrapping in `Zeroizing`.
    pub fn from_passphrase(passphrase: String) -> Self {
        SecretMaterial::Passphrase(Zeroizing::new(passphrase))
    }
}

/// Parse a `MemoryType` string (`episodic`, `semantic`, `procedural`, `working`).
pub fn parse_memory_type(s: &str) -> Result<MemoryType> {
    MemoryType::parse(s).ok_or_else(|| {
        invalid_err(format!(
            "unknown memory type '{s}' (expected episodic, semantic, procedural, or working)"
        ))
    })
}

/// Parse a memory ULID string.
pub fn parse_ulid(id: &str) -> Result<Ulid> {
    Ulid::from_string(id.trim()).map_err(|_| invalid_err(format!("invalid memory id '{id}'")))
}

/// Parse optional `KdfParams` preset (`default`, `secure`, `fast`).
pub fn parse_kdf(name: Option<&str>) -> Result<KdfParams> {
    match name.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("default") => Ok(KdfParams::default()),
        Some("secure") => Ok(KdfParams::secure()),
        Some("fast") => Ok(KdfParams::fast()),
        Some(other) => Err(invalid_err(format!(
            "unknown kdf preset '{other}' (expected default, secure, or fast)"
        ))),
    }
}

/// Parse optional visibility list into a [`VisibilitySet`], defaulting to
/// [`VisibilitySet::DEFAULT`] (`public` + `team`, excluding `private`).
pub fn parse_visibility_set(levels: Option<Vec<String>>) -> Result<VisibilitySet> {
    match levels {
        None => Ok(VisibilitySet::DEFAULT),
        Some(v) if v.is_empty() => Ok(VisibilitySet::DEFAULT),
        Some(v) => VisibilitySet::parse(&v).map_err(to_napi),
    }
}

/// Validate a single visibility level string (`public`, `team`, `private`).
pub fn validate_visibility(level: &str) -> Result<String> {
    let trimmed = level.trim().to_ascii_lowercase();
    if mnemo_engine::VISIBILITY_LEVELS.contains(&trimmed.as_str()) {
        Ok(trimmed)
    } else {
        Err(invalid_err(format!(
            "unknown visibility '{level}' (expected public, team, or private)"
        )))
    }
}

/// Parse a JSON filter object matching `mnemo-python` & MCP filter semantics.
pub fn parse_filter(val: Value) -> Result<Filter> {
    let obj = val
        .as_object()
        .ok_or_else(|| invalid_err("filter must be a plain object"))?;
    let mut f = Filter::default();

    if let Some(sess) = obj.get("sessionId").or_else(|| obj.get("session_id")) {
        let s = sess
            .as_str()
            .ok_or_else(|| invalid_err("filter.sessionId must be a string"))?;
        f = f.with_session(s.to_string());
    }

    if let Some(meta_val) = obj.get("metadata") {
        let meta = meta_val
            .as_object()
            .ok_or_else(|| invalid_err("filter.metadata must be an object"))?;
        for (key, v) in meta {
            if let Some(op_obj) = v.as_object() {
                let mut saw_known = false;
                let mut min: Option<f64> = None;
                let mut max: Option<f64> = None;
                let mut range_pending = false;
                for (op, ov) in op_obj {
                    match op.as_str() {
                        "$exists" => {
                            saw_known = true;
                            let b = ov.as_bool().ok_or_else(|| {
                                invalid_err(format!(
                                    "filter.metadata.{key}.$exists must be boolean"
                                ))
                            })?;
                            if b {
                                f = f.metadata_exists(key.clone());
                            } else {
                                return Err(invalid_err(format!(
                                    "filter.metadata.{key}.$exists=false is not supported; omit the term instead"
                                )));
                            }
                        }
                        "$in" => {
                            saw_known = true;
                            let arr = ov.as_array().ok_or_else(|| {
                                invalid_err(format!("filter.metadata.{key}.$in must be an array"))
                            })?;
                            f = f.metadata_in(key.clone(), arr.clone());
                        }
                        "$gte" => {
                            saw_known = true;
                            range_pending = true;
                            min = Some(ov.as_f64().ok_or_else(|| {
                                invalid_err(format!("filter.metadata.{key}.$gte must be a number"))
                            })?);
                        }
                        "$lte" => {
                            saw_known = true;
                            range_pending = true;
                            max = Some(ov.as_f64().ok_or_else(|| {
                                invalid_err(format!("filter.metadata.{key}.$lte must be a number"))
                            })?);
                        }
                        other => {
                            return Err(invalid_err(format!(
                                "filter.metadata.{key}: unknown operator '{other}' (expected $exists, $in, $gte, $lte)"
                            )));
                        }
                    }
                }
                if range_pending {
                    f = f.metadata_range(key.clone(), min, max);
                }
                if !saw_known {
                    f = f.metadata_eq(key.clone(), v.clone());
                }
            } else {
                f = f.metadata_eq(key.clone(), v.clone());
            }
        }
    }

    Ok(f)
}

/// Convert [`WriteOutcome`] to its stable string label.
pub fn write_outcome_str(o: WriteOutcome) -> String {
    match o {
        WriteOutcome::Added => "added".to_string(),
        WriteOutcome::Superseded => "superseded".to_string(),
        WriteOutcome::Updated => "updated".to_string(),
        WriteOutcome::Unchanged => "unchanged".to_string(),
    }
}

/// Parse an [`EssenceSection`] string.
pub fn parse_essence_section(s: &str) -> Result<EssenceSection> {
    match s.trim().to_ascii_lowercase().as_str() {
        "state" => Ok(EssenceSection::State),
        "decisions" => Ok(EssenceSection::Decisions),
        "open" => Ok(EssenceSection::Open),
        "next" => Ok(EssenceSection::Next),
        "timeline" => Ok(EssenceSection::Timeline),
        other => Err(invalid_err(format!(
            "unknown essence section '{other}' (expected state, decisions, open, next, or timeline)"
        ))),
    }
}

/// Parse an [`EssenceScope`] from optional `thread` / `project` flags.
pub fn parse_essence_scope(thread: Option<String>, project: Option<bool>) -> Result<EssenceScope> {
    let is_project = project.unwrap_or(false);
    match (thread, is_project) {
        (Some(t), false) if !t.trim().is_empty() => Ok(EssenceScope::Thread(t)),
        (None, true) => Ok(EssenceScope::Project),
        (Some(_), true) => Err(invalid_err("pass either thread or project: true, not both")),
        _ => Ok(EssenceScope::Project),
    }
}

/// Build optional [`ConfirmOpts`] when a remember call passes `confirm: true`.
pub fn build_inline_confirm_opts(
    confirm: Option<bool>,
    confirmed_by: Option<String>,
) -> Option<ConfirmOpts> {
    if !confirm.unwrap_or(false) {
        return None;
    }
    let mut co = ConfirmOpts::via("cli");
    if let Some(by) = confirmed_by {
        co = co.by(by);
    }
    Some(co)
}

/// Confirm a keyed upsert inside the same write lock, preserving
/// `WriteOutcome::Unchanged` and historical `_mnemo.confirmed_at` when an
/// identical write targets an already-confirmed record (`RB-027.1`).
pub fn confirm_keyed_if_needed(
    db: &mut mnemo_engine::Mnemo,
    id: &Ulid,
    outcome: WriteOutcome,
    co: ConfirmOpts,
) -> mnemo_engine::Result<()> {
    if outcome == WriteOutcome::Unchanged && co.refs.is_empty() {
        if let Ok(live) = db.get(id) {
            if live
                .metadata
                .contains_key(mnemo_engine::MNEMO_META_CONFIRMED_AT)
            {
                return Ok(());
            }
        }
    }
    db.confirm_memory(&id.to_string(), co)?;
    Ok(())
}

/// Apply common metadata / provenance fields onto a [`Memory`].
#[allow(clippy::too_many_arguments)]
pub fn apply_memory_opts(
    mut mem: Memory,
    importance: Option<f64>,
    agent_id: Option<String>,
    session_id: Option<String>,
    ttl_secs: Option<i64>,
    shared: Option<bool>,
    metadata: Option<Value>,
    visibility: Option<String>,
    as_of: Option<i64>,
    review_by: Option<i64>,
    refs: Option<Vec<String>>,
    links: Option<Vec<String>>,
    epistemic: Option<String>,
    confirm: Option<bool>,
    pinned: Option<bool>,
    pin_scope: Option<String>,
) -> Result<Memory> {
    if let Some(i) = importance {
        mem = mem.with_importance(i as f32);
    }
    if let Some(a) = agent_id {
        mem = mem.with_agent(a);
    }
    if let Some(s) = session_id {
        mem = mem.with_session(s);
    }
    if let Some(t) = ttl_secs {
        mem = mem.with_ttl(t);
    }
    if shared.unwrap_or(false) {
        mem = mem.with_scope(Scope::Shared);
    }
    if let Some(meta_val) = metadata {
        let map = meta_val
            .as_object()
            .ok_or_else(|| invalid_err("metadata must be a plain JSON object"))?;
        for (k, v) in map {
            mem.metadata.insert(k.clone(), v.clone());
        }
    }
    if let Some(vis) = visibility {
        let valid = validate_visibility(&vis)?;
        mem.metadata
            .insert(MNEMO_META_VISIBILITY.into(), Value::String(valid));
    }
    if let Some(ts) = as_of {
        mem.metadata
            .insert(MNEMO_META_AS_OF.into(), Value::Number(ts.into()));
    }
    if let Some(ts) = review_by {
        mem.metadata
            .insert(MNEMO_META_REVIEW_BY.into(), Value::Number(ts.into()));
    }
    if let Some(ref_list) = refs {
        let cleaned: Vec<Value> = ref_list
            .into_iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .map(Value::String)
            .collect();
        if !cleaned.is_empty() {
            mem.metadata
                .insert(MNEMO_META_REFS.into(), Value::Array(cleaned));
        }
    }
    if let Some(link_list) = links {
        let cleaned: Vec<Value> = link_list
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .map(Value::String)
            .collect();
        if !cleaned.is_empty() {
            mem.metadata
                .insert(MNEMO_META_LINKS.into(), Value::Array(cleaned));
        }
    }
    let want_confirm = confirm.unwrap_or(false);
    if let Some(ep) = epistemic {
        let normalized = ep.trim().to_ascii_lowercase();
        if !mnemo_engine::EPISTEMIC_VALUES.contains(&normalized.as_str()) {
            return Err(invalid_err(format!(
                "invalid epistemic value '{ep}' (expected one of {})",
                mnemo_engine::EPISTEMIC_VALUES.join(", ")
            )));
        }
        if want_confirm && normalized == "hypothesis" {
            return Err(invalid_err(
                "cannot pass both epistemic='hypothesis' and confirm=true",
            ));
        }
        mem.metadata
            .insert(MNEMO_META_EPISTEMIC.into(), Value::String(normalized));
    } else if want_confirm {
        // RB-027.1: pre-stamp `_mnemo.epistemic = "fact"` before `remember` /
        // `remember_keyed` so repeated keyed writes with `confirm: true` match
        // live metadata and return `WriteOutcome::Unchanged` (RB-026.1 parity).
        mem.metadata
            .insert(MNEMO_META_EPISTEMIC.into(), Value::String("fact".into()));
    }
    let cleaned_scope = match pin_scope {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(invalid_err("pinScope must not be empty"));
            }
            Some(trimmed)
        }
        None => None,
    };
    if pinned == Some(false) && cleaned_scope.is_some() {
        return Err(invalid_err(
            "cannot pass both pinned=false and non-empty pinScope",
        ));
    }
    if pinned.unwrap_or(false) || cleaned_scope.is_some() {
        mem.metadata
            .insert(MNEMO_META_PINNED.into(), Value::Bool(true));
        if let Some(s) = cleaned_scope {
            mem.metadata
                .insert(MNEMO_META_PIN_SCOPE.into(), Value::String(s));
        }
    }
    Ok(mem)
}

/// Build [`SharedOptions`] from JS option fields.
pub fn build_shared_options(
    allow_network_fs: Option<bool>,
    lock_timeout_ms: Option<u32>,
) -> SharedOptions {
    let mut opts = SharedOptions::default();
    if let Some(allow) = allow_network_fs {
        opts.allow_network_fs = allow;
    }
    if let Some(ms) = lock_timeout_ms {
        opts.deadline = Duration::from_millis(u64::from(ms));
    }
    opts
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn metadata_string_array(meta: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    meta.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

// =========================================================================
// Option bags (JS -> Rust)
// =========================================================================

#[napi(object)]
#[derive(Default)]
pub struct OpenOptions {
    pub passphrase: Option<String>,
    pub key: Option<Uint8Array>,
    pub read_only: Option<bool>,
    pub shared: Option<bool>,
    pub allow_network_fs: Option<bool>,
    pub lock_timeout_ms: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct CreateOptions {
    pub dimensions: Option<u32>,
    /// `'default' | 'secure' | 'fast'`
    pub kdf: Option<String>,
    pub key: Option<Uint8Array>,
}

#[napi(object)]
#[derive(Default)]
pub struct KeychainOpenOptions {
    pub read_only: Option<bool>,
    pub shared: Option<bool>,
    pub allow_network_fs: Option<bool>,
    pub lock_timeout_ms: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct SharedOpenOptions {
    pub passphrase: Option<String>,
    pub key: Option<Uint8Array>,
    pub allow_network_fs: Option<bool>,
    pub lock_timeout_ms: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct EmbedderIdentityInput {
    pub name: String,
    pub dimensions: u32,
    pub normalize: Option<bool>,
    pub query_convention: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct RememberOptions {
    pub memory_type: Option<String>,
    pub importance: Option<f64>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub ttl_secs: Option<i64>,
    pub shared: Option<bool>,
    pub metadata: Option<Value>,
    pub visibility: Option<String>,
    pub as_of: Option<i64>,
    pub review_by: Option<i64>,
    pub refs: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
    pub epistemic: Option<String>,
    pub confirm: Option<bool>,
    pub confirmed_by: Option<String>,
    pub pinned: Option<bool>,
    pub pin_scope: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct RememberTextOptions {
    pub memory_type: Option<String>,
    pub importance: Option<f64>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub ttl_secs: Option<i64>,
    pub shared: Option<bool>,
    pub metadata: Option<Value>,
    pub visibility: Option<String>,
    pub as_of: Option<i64>,
    pub review_by: Option<i64>,
    pub refs: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
    pub epistemic: Option<String>,
    pub confirm: Option<bool>,
    pub confirmed_by: Option<String>,
    pub pinned: Option<bool>,
    pub pin_scope: Option<String>,
    pub key: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct UpdateOptions {
    pub content: Option<String>,
    pub vector: Option<VectorInput>,
    pub importance: Option<f64>,
    pub ttl_secs: Option<i64>,
    pub clear_ttl: Option<bool>,
    pub metadata_set: Option<Value>,
    pub metadata_remove: Option<Vec<String>>,
    pub visibility: Option<String>,
    pub pinned: Option<bool>,
    pub pin_scope: Option<Either<String, Null>>,
}

#[napi(object)]
#[derive(Default)]
pub struct RecallOptions {
    pub top_k: Option<u32>,
    pub max_bytes: Option<u32>,
    pub memory_types: Option<Vec<String>>,
    pub agent_id: Option<String>,
    pub filter: Option<Value>,
    pub confirmed_only: Option<bool>,
    pub visibility: Option<Vec<String>>,
    pub keywords: Option<String>,
    pub track_access: Option<bool>,
}

#[napi(object)]
#[derive(Default)]
pub struct ConfirmOptions {
    pub refs: Option<Vec<String>>,
    pub confirmed_by: Option<String>,
    /// `'cli' | 'mcp' | 'inspect' | 'git-commit'` (default `'cli'`).
    pub confirmed_via: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct WhyOptionsObj {
    pub as_of: Option<i64>,
    pub between: Option<String>,
    pub budget_bytes: Option<u32>,
    pub workdir: Option<String>,
    pub brain: Option<String>,
    pub agent_id: Option<String>,
}

#[napi(object)]
#[derive(Default)]
pub struct BriefOptionsObj {
    pub since: Option<String>,
    pub ref_prefix: Option<String>,
    pub pr: Option<bool>,
    pub budget_bytes: Option<u32>,
    pub workdir: Option<String>,
}

#[napi(object)]
pub struct ThreadTurnInput {
    pub turn_id: String,
    pub role: String,
    pub content: String,
    pub timestamp: Option<i64>,
}

impl ThreadTurnInput {
    pub fn into_engine(self) -> ThreadTurn {
        ThreadTurn {
            turn_id: self.turn_id,
            role: self.role,
            content: self.content,
            timestamp: self.timestamp,
        }
    }
}

#[napi(object)]
#[derive(Default)]
pub struct ThreadSearchOptions {
    pub thread_id: Option<String>,
    pub top_k: Option<u32>,
    pub max_bytes: Option<u32>,
    pub visibility: Option<Vec<String>>,
    pub vector: Option<VectorInput>,
    /// Optional number of immediately preceding same-thread non-marker turns
    /// (`0..=3`, default `0`) to attach as sanitized `<= 200 B` snippets.
    pub context_turns: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct ThreadReadOptions {
    pub from_seq: Option<u32>,
    pub to_seq: Option<u32>,
    pub max_bytes: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct EssenceRenderOptions {
    pub thread: Option<String>,
    pub project: Option<bool>,
    pub max_bytes: Option<u32>,
    pub with_ids: Option<bool>,
}

#[napi(object)]
pub struct EssenceAddOptions {
    pub section: String,
    pub text: String,
    pub thread: Option<String>,
    pub project: Option<bool>,
    pub refs: Option<Vec<String>>,
    pub vector: Option<VectorInput>,
}

#[napi(object)]
#[derive(Default)]
pub struct EssenceUpdateOptions {
    pub text: Option<String>,
    pub status: Option<String>,
    pub refs: Option<Vec<String>>,
}

#[napi(object)]
#[derive(Default)]
pub struct CachePutOptions {
    pub ttl_secs: Option<i64>,
    pub content_type: Option<String>,
    pub cost_hint_ms: Option<u32>,
}

#[napi(object)]
pub struct SemanticCachePutOptions {
    pub model: String,
    pub ttl_secs: Option<i64>,
    pub content_type: Option<String>,
    pub cost_hint_ms: Option<u32>,
}

#[napi(object)]
pub struct SemanticCacheGetOptions {
    pub model: String,
    pub threshold: Option<f64>,
}

#[napi(object)]
#[derive(Default)]
pub struct BrainSetOpenOptions {
    pub passphrase: Option<String>,
    pub key: Option<Uint8Array>,
    pub allow_network_fs: Option<bool>,
    pub lock_timeout_ms: Option<u32>,
}

#[napi(object)]
#[derive(Default)]
pub struct AttachOptions {
    /// `'ro'` (default) or `'rw'`.
    pub mode: Option<String>,
    pub passphrase: Option<String>,
    pub key: Option<Uint8Array>,
}

#[napi(object)]
#[derive(Default)]
pub struct FederatedRecallOptions {
    pub top_k: Option<u32>,
    pub max_bytes: Option<u32>,
    pub brain: Option<String>,
    pub memory_types: Option<Vec<String>>,
    pub agent_id: Option<String>,
    pub filter: Option<Value>,
    pub keywords: Option<String>,
    pub visibility: Option<Vec<String>>,
    pub confirmed_only: Option<bool>,
}

#[napi(object)]
#[derive(Default)]
pub struct BrainSetRememberOptions {
    pub memory_type: Option<String>,
    /// Target brain alias (`'primary'` / omitted = primary; explicit alias for `:rw` attached).
    pub brain: Option<String>,
    pub vector: Option<VectorInput>,
    pub agent_id: Option<String>,
    pub importance: Option<f64>,
    pub session_id: Option<String>,
    pub ttl_secs: Option<i64>,
    pub shared: Option<bool>,
    pub metadata: Option<Value>,
    pub key: Option<String>,
    pub visibility: Option<String>,
    pub refs: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
    pub epistemic: Option<String>,
    pub confirm: Option<bool>,
    pub confirmed_by: Option<String>,
    pub pinned: Option<bool>,
    pub pin_scope: Option<String>,
}

// =========================================================================
// Output DTOs (Rust -> JS)
// =========================================================================

#[napi(object)]
pub struct RecallHit {
    pub id: String,
    pub content: String,
    pub memory_type: String,
    pub score: f64,
    pub similarity: f64,
    pub importance: f64,
    pub agent: String,
    pub session: Option<String>,
    pub created_at: i64,
    pub key: Option<String>,
    pub epistemic: String,
    pub badge: String,
    pub refs: Vec<String>,
    pub metadata: Value,
}

impl From<RecallResult> for RecallHit {
    fn from(h: RecallResult) -> Self {
        let now = now_unix_secs();
        let ep = classify_memory(&h.memory, now, &[]);
        let key = h
            .memory
            .metadata
            .get(MNEMO_META_KEY)
            .and_then(Value::as_str)
            .map(String::from);
        let refs = metadata_string_array(&h.memory.metadata, MNEMO_META_REFS);
        let meta_obj: serde_json::Map<String, Value> = h.memory.metadata.into_iter().collect();
        RecallHit {
            id: h.memory.id.to_string(),
            content: h.memory.content,
            memory_type: h.memory.memory_type.as_str().to_string(),
            score: f64::from(h.score),
            similarity: f64::from(h.similarity),
            importance: f64::from(h.memory.importance),
            agent: h.memory.agent_id,
            session: h.memory.session_id,
            created_at: h.memory.created_at,
            key,
            epistemic: ep.label().to_string(),
            badge: ep.badge(),
            refs,
            metadata: Value::Object(meta_obj),
        }
    }
}

#[napi(object)]
pub struct RecallResponseObj {
    pub hits: Vec<RecallHit>,
    pub truncated: bool,
    pub hint: Option<String>,
}

#[napi(object)]
pub struct MemoryObject {
    pub id: String,
    pub content: String,
    pub memory_type: String,
    pub vector: Float32Array,
    pub importance: f64,
    pub agent: String,
    pub session: Option<String>,
    pub created_at: i64,
    pub access_count: u32,
    pub key: Option<String>,
    pub epistemic: String,
    pub badge: String,
    pub refs: Vec<String>,
    pub links: Vec<String>,
    pub visibility: String,
    pub metadata: Value,
}

impl From<Memory> for MemoryObject {
    fn from(m: Memory) -> Self {
        let now = now_unix_secs();
        let ep = classify_memory(&m, now, &[]);
        let vis = mnemo_engine::visibility_of(&m).to_string();
        let key = m
            .metadata
            .get(MNEMO_META_KEY)
            .and_then(Value::as_str)
            .map(String::from);
        let refs = metadata_string_array(&m.metadata, MNEMO_META_REFS);
        let links = metadata_string_array(&m.metadata, MNEMO_META_LINKS);
        let meta_obj: serde_json::Map<String, Value> = m.metadata.into_iter().collect();
        MemoryObject {
            id: m.id.to_string(),
            content: m.content,
            memory_type: m.memory_type.as_str().to_string(),
            vector: Float32Array::new(m.vector),
            importance: f64::from(m.importance),
            agent: m.agent_id,
            session: m.session_id,
            created_at: m.created_at,
            access_count: m.access_count,
            key,
            epistemic: ep.label().to_string(),
            badge: ep.badge(),
            refs,
            links,
            visibility: vis,
            metadata: Value::Object(meta_obj),
        }
    }
}

#[napi(object)]
pub struct KeyedWriteResult {
    pub id: String,
    /// `'added' | 'superseded' | 'unchanged'`
    pub outcome: String,
}

#[napi(object)]
pub struct DbStats {
    pub memories: u32,
    pub deleted: u32,
    pub dimensions: u32,
    pub file_bytes: f64,
    pub encrypted: bool,
    pub wal_pages: u32,
    pub recall_mode: String,
}

impl From<Stats> for DbStats {
    fn from(s: Stats) -> Self {
        DbStats {
            memories: s.memories as u32,
            deleted: s.deleted as u32,
            dimensions: s.dimensions as u32,
            file_bytes: s.file_bytes as f64,
            encrypted: s.encrypted,
            wal_pages: s.wal_pages as u32,
            recall_mode: s.recall_mode.as_str().to_string(),
        }
    }
}

#[napi(object)]
pub struct VerifyReportObj {
    pub ok: bool,
    pub records: u32,
    pub zero_vector_memories: u32,
    pub keyword_tokenizer: Option<String>,
}

impl From<VerifyReport> for VerifyReportObj {
    fn from(r: VerifyReport) -> Self {
        VerifyReportObj {
            ok: true,
            records: r.records as u32,
            zero_vector_memories: r.zero_vector_memories as u32,
            keyword_tokenizer: r.keyword_tokenizer.map(|t| format!("{t:?}").to_lowercase()),
        }
    }
}

#[napi(object)]
pub struct CompactReportObj {
    pub before: u32,
    pub after: u32,
    pub cache_before: u32,
    pub cache_after: u32,
    pub zero_vector_manifests: u32,
    pub zero_vector_memories: u32,
    pub folded_marker_turns: u32,
}

impl From<CompactReport> for CompactReportObj {
    fn from(r: CompactReport) -> Self {
        CompactReportObj {
            before: r.before as u32,
            after: r.after as u32,
            cache_before: r.cache_before as u32,
            cache_after: r.cache_after as u32,
            zero_vector_manifests: r.zero_vector_manifests as u32,
            zero_vector_memories: r.zero_vector_memories as u32,
            folded_marker_turns: r.folded_marker_turns as u32,
        }
    }
}

#[napi(object)]
pub struct SnapshotObject {
    pub txn_id: i64,
    pub created_at: i64,
    pub memory_count: i64,
}

impl From<SnapshotInfo> for SnapshotObject {
    fn from(s: SnapshotInfo) -> Self {
        SnapshotObject {
            txn_id: s.txn_id as i64,
            created_at: s.created_at,
            memory_count: s.memory_count as i64,
        }
    }
}

#[napi(object)]
pub struct WhyEntryObj {
    pub id: String,
    pub key: Option<String>,
    pub content: String,
    pub epistemic: String,
    pub badge: String,
    pub created_at: i64,
    pub updated_at: Option<i64>,
    pub invalid_at: Option<i64>,
    pub refs: Vec<String>,
    pub links: Vec<String>,
    pub match_reason: String,
    pub score: Option<f64>,
    pub brain: Option<String>,
    pub brain_mode: Option<String>,
    pub stale_reasons: Option<Vec<String>>,
    pub superseded_by: Option<String>,
    pub confirmed_by: Option<String>,
    pub confirmed_at: Option<i64>,
}

impl From<WhyEntry> for WhyEntryObj {
    fn from(e: WhyEntry) -> Self {
        let label = e.epistemic.label().to_string();
        let (stale_reasons, superseded_by, confirmed_by, confirmed_at) = match e.epistemic {
            EpistemicState::Fact {
                confirmed_by,
                confirmed_at,
                ..
            } => (None, None, confirmed_by, Some(confirmed_at)),
            EpistemicState::Stale { reasons } => (Some(reasons), None, None, None),
            EpistemicState::Superseded { by } => (None, by, None, None),
            _ => (None, None, None, None),
        };
        WhyEntryObj {
            id: e.id,
            key: e.key,
            content: e.content,
            epistemic: label,
            badge: e.badge,
            created_at: e.created_at,
            updated_at: e.updated_at,
            invalid_at: e.invalid_at,
            refs: e.refs,
            links: e.links,
            match_reason: e.match_reason,
            score: e.score.map(f64::from),
            brain: e.brain,
            brain_mode: e.brain_mode,
            stale_reasons,
            superseded_by,
            confirmed_by,
            confirmed_at,
        }
    }
}

#[napi(object)]
pub struct WhyRelatedTaskObj {
    pub slug: String,
    pub title: String,
    pub status: String,
    pub refs: Vec<String>,
    pub updated_at: i64,
}

impl From<WhyRelatedTask> for WhyRelatedTaskObj {
    fn from(t: WhyRelatedTask) -> Self {
        WhyRelatedTaskObj {
            slug: t.slug,
            title: t.title,
            status: t.status,
            refs: t.refs,
            updated_at: t.updated_at,
        }
    }
}

#[napi(object)]
pub struct WhyRelatedFindingObj {
    pub id: String,
    pub category: String,
    pub priority: String,
    pub status: String,
    pub title: String,
    pub refs: Vec<String>,
}

impl From<WhyRelatedFinding> for WhyRelatedFindingObj {
    fn from(f: WhyRelatedFinding) -> Self {
        WhyRelatedFindingObj {
            id: f.id,
            category: f.category,
            priority: f.priority,
            status: f.status,
            title: f.title,
            refs: f.refs,
        }
    }
}

#[napi(object)]
pub struct WhyOpenQuestionObj {
    pub id: String,
    pub content: String,
    pub created_at: i64,
}

impl From<WhyOpenQuestion> for WhyOpenQuestionObj {
    fn from(q: WhyOpenQuestion) -> Self {
        WhyOpenQuestionObj {
            id: q.id,
            content: q.content,
            created_at: q.created_at,
        }
    }
}

#[napi(object)]
pub struct WhyReportObj {
    pub target: String,
    pub as_of: Option<i64>,
    pub status: String,
    pub status_badge: String,
    pub facts: Vec<WhyEntryObj>,
    pub unconfirmed: Vec<WhyEntryObj>,
    pub hypotheses: Vec<WhyEntryObj>,
    pub history: Vec<WhyEntryObj>,
    pub related_tasks: Vec<WhyRelatedTaskObj>,
    pub related_findings: Vec<WhyRelatedFindingObj>,
    pub open_questions: Vec<WhyOpenQuestionObj>,
    pub federated: bool,
    pub degraded: Vec<String>,
    pub truncated: bool,
    pub rendered: String,
}

impl WhyReportObj {
    /// Convert a [`WhyReport`] into a JS DTO, enforcing secret and home-path
    /// redaction (`mnemo_engine::redact::sanitize_for_share`) across all
    /// emitted text (`REV-033.4` privacy invariant).
    pub fn from_report(mut report: WhyReport, budget: usize) -> Self {
        sanitize_why_report(&mut report);
        let (rendered, trunc) = report.render_text(budget);
        WhyReportObj {
            target: report.target,
            as_of: report.as_of,
            status: report.status,
            status_badge: report.status_badge,
            facts: report.facts.into_iter().map(Into::into).collect(),
            unconfirmed: report.unconfirmed.into_iter().map(Into::into).collect(),
            hypotheses: report.hypotheses.into_iter().map(Into::into).collect(),
            history: report.history.into_iter().map(Into::into).collect(),
            related_tasks: report.related_tasks.into_iter().map(Into::into).collect(),
            related_findings: report
                .related_findings
                .into_iter()
                .map(Into::into)
                .collect(),
            open_questions: report.open_questions.into_iter().map(Into::into).collect(),
            federated: report.federated,
            degraded: report.degraded,
            truncated: report.truncated || trunc,
            rendered,
        }
    }
}

fn sanitize_why_entry(e: &mut WhyEntry) {
    use mnemo_engine::redact::sanitize_for_share;
    e.content = sanitize_for_share(&e.content);
    e.badge = sanitize_for_share(&e.badge);
    if let Some(ref mut k) = e.key {
        *k = sanitize_for_share(k);
    }
    for r in &mut e.refs {
        *r = sanitize_for_share(r);
    }
    for l in &mut e.links {
        *l = sanitize_for_share(l);
    }
    if let Some(ref mut eid) = e.event_id {
        *eid = sanitize_for_share(eid);
    }
    if let Some(ref mut msg) = e.commit_message {
        *msg = sanitize_for_share(msg);
    }
    for ck in &mut e.coupled_keys {
        *ck = sanitize_for_share(ck);
    }
    match &mut e.epistemic {
        EpistemicState::Fact {
            sources,
            confirmed_by,
            ..
        } => {
            for s in sources.iter_mut() {
                *s = sanitize_for_share(s);
            }
            if let Some(actor) = confirmed_by {
                *actor = sanitize_for_share(actor);
            }
        }
        EpistemicState::Stale { reasons } => {
            for r in reasons.iter_mut() {
                *r = sanitize_for_share(r);
            }
        }
        _ => {}
    }
}

fn sanitize_why_report(report: &mut WhyReport) {
    use mnemo_engine::redact::sanitize_for_share;
    report.target = sanitize_for_share(&report.target);
    for e in &mut report.facts {
        sanitize_why_entry(e);
    }
    for e in &mut report.unconfirmed {
        sanitize_why_entry(e);
    }
    for e in &mut report.hypotheses {
        sanitize_why_entry(e);
    }
    for e in &mut report.history {
        sanitize_why_entry(e);
    }
    for t in &mut report.related_tasks {
        t.slug = sanitize_for_share(&t.slug);
        t.title = sanitize_for_share(&t.title);
        for r in &mut t.refs {
            *r = sanitize_for_share(r);
        }
    }
    for f in &mut report.related_findings {
        f.id = sanitize_for_share(&f.id);
        f.title = sanitize_for_share(&f.title);
        for r in &mut f.refs {
            *r = sanitize_for_share(r);
        }
    }
    for q in &mut report.open_questions {
        q.content = sanitize_for_share(&q.content);
    }
    for d in &mut report.degraded {
        *d = sanitize_for_share(d);
    }
}

#[napi(object)]
pub struct BriefReportObj {
    pub since_label: Option<String>,
    pub since_ts: Option<i64>,
    pub ref_prefix: Option<String>,
    pub facts: Vec<WhyEntryObj>,
    pub unconfirmed: Vec<WhyEntryObj>,
    pub hypotheses: Vec<WhyEntryObj>,
    pub superseded_or_stale: Vec<WhyEntryObj>,
    pub unknowns: Vec<String>,
    pub pr_trailers: Vec<String>,
    pub truncated: bool,
    pub markdown: String,
}

impl BriefReportObj {
    pub fn from_report(report: BriefReport, budget: usize) -> Self {
        let (markdown, trunc) = report.render_markdown(budget);
        BriefReportObj {
            since_label: report.since_label,
            since_ts: report.since_ts,
            ref_prefix: report.ref_prefix,
            facts: report.facts.into_iter().map(Into::into).collect(),
            unconfirmed: report.unconfirmed.into_iter().map(Into::into).collect(),
            hypotheses: report.hypotheses.into_iter().map(Into::into).collect(),
            superseded_or_stale: report
                .superseded_or_stale
                .into_iter()
                .map(Into::into)
                .collect(),
            unknowns: report.unknowns,
            pr_trailers: report.pr_trailers,
            truncated: report.truncated || trunc,
            markdown,
        }
    }
}

#[napi(object)]
pub struct WikiCountsObj {
    pub decisions: u32,
    pub dead_ends: u32,
    pub lessons: u32,
    pub invariants: u32,
    pub hypotheses: u32,
    pub total_live: u32,
}

#[napi(object)]
pub struct WikiRenderResultObj {
    pub files: std::collections::HashMap<String, String>,
    pub counts: WikiCountsObj,
}

impl From<mnemo_engine::WikiRenderResult> for WikiRenderResultObj {
    fn from(res: mnemo_engine::WikiRenderResult) -> Self {
        WikiRenderResultObj {
            files: res.files.into_iter().collect(),
            counts: WikiCountsObj {
                decisions: res.counts.decisions as u32,
                dead_ends: res.counts.dead_ends as u32,
                lessons: res.counts.lessons as u32,
                invariants: res.counts.invariants as u32,
                hypotheses: res.counts.hypotheses as u32,
                total_live: res.counts.total_live as u32,
            },
        }
    }
}

#[napi(object)]
pub struct IngestReportObj {
    pub added_records: u32,
    pub skipped_existing_turns: u32,
    pub truncated_turns: u32,
    pub chunked_turns: u32,
}

impl From<IngestReport> for IngestReportObj {
    fn from(r: IngestReport) -> Self {
        IngestReportObj {
            added_records: r.added_records as u32,
            skipped_existing_turns: r.skipped_existing_turns as u32,
            truncated_turns: r.truncated_turns as u32,
            chunked_turns: r.chunked_turns as u32,
        }
    }
}

#[napi(object)]
pub struct ThreadSummaryObj {
    pub thread_id: String,
    pub turn_count: u32,
    pub real_turn_count: u32,
    pub essence_items: u32,
    pub first_ts: i64,
    pub last_ts: i64,
    pub essence_preview: Option<String>,
}

impl From<ThreadSummary> for ThreadSummaryObj {
    fn from(t: ThreadSummary) -> Self {
        ThreadSummaryObj {
            thread_id: t.thread_id,
            turn_count: t.turn_count as u32,
            real_turn_count: t.real_turn_count as u32,
            essence_items: t.essence_items as u32,
            first_ts: t.first_ts,
            last_ts: t.last_ts,
            essence_preview: t.essence_preview,
        }
    }
}

#[napi(object)]
pub struct TurnContextSnippetObj {
    pub seq: u32,
    pub role: String,
    pub content: String,
}

impl From<TurnContextSnippet> for TurnContextSnippetObj {
    fn from(c: TurnContextSnippet) -> Self {
        TurnContextSnippetObj {
            seq: c.seq as u32,
            role: c.role,
            content: c.content,
        }
    }
}

#[napi(object)]
pub struct ThreadSearchHitObj {
    pub thread_id: String,
    pub turn_seq: u32,
    pub turn_id: String,
    pub role: String,
    pub snippet: String,
    pub score: f64,
    pub created_at: i64,
    pub preceding_context: Option<Vec<TurnContextSnippetObj>>,
}

impl From<ThreadSearchHit> for ThreadSearchHitObj {
    fn from(h: ThreadSearchHit) -> Self {
        let preceding_context = if h.preceding_context.is_empty() {
            None
        } else {
            Some(h.preceding_context.into_iter().map(Into::into).collect())
        };
        ThreadSearchHitObj {
            thread_id: h.thread_id,
            turn_seq: h.turn_seq as u32,
            turn_id: h.turn_id,
            role: h.role,
            snippet: h.snippet,
            score: f64::from(h.score),
            created_at: h.created_at,
            preceding_context,
        }
    }
}

#[napi(object)]
pub struct ThreadReadTurnObj {
    pub turn_seq: u32,
    pub turn_id: String,
    pub role: String,
    pub content: String,
    pub created_at: i64,
    pub markers_only: bool,
}

#[napi(object)]
pub struct ThreadReadResultObj {
    pub thread_id: String,
    pub total_turns_in_range: u32,
    pub returned_turns: u32,
    pub turns: Vec<ThreadReadTurnObj>,
    pub truncated: bool,
    pub next_seq: Option<u32>,
}

impl From<ThreadReadResult> for ThreadReadResultObj {
    fn from(r: ThreadReadResult) -> Self {
        ThreadReadResultObj {
            thread_id: r.thread_id,
            total_turns_in_range: r.total_turns_in_range as u32,
            returned_turns: r.returned_turns as u32,
            turns: r
                .turns
                .into_iter()
                .map(|t| ThreadReadTurnObj {
                    turn_seq: t.turn_seq as u32,
                    turn_id: t.turn_id,
                    role: t.role,
                    content: t.content,
                    created_at: t.created_at,
                    markers_only: t.markers_only,
                })
                .collect(),
            truncated: r.truncated,
            next_seq: r.next_seq.map(|n| n as u32),
        }
    }
}

#[napi(object)]
pub struct CacheValueObj {
    pub value: Buffer,
    pub content_type: String,
    pub created_at: i64,
    pub accessed_at: i64,
    pub access_count: u32,
    pub ttl_secs: Option<i64>,
    pub similarity: Option<f64>,
}

#[napi(object)]
pub struct CacheStatsObj {
    pub entries: u32,
    pub bytes: f64,
    pub hits: f64,
    pub misses: f64,
    pub hit_rate: f64,
    pub evictions: f64,
}

impl From<CacheStats> for CacheStatsObj {
    fn from(s: CacheStats) -> Self {
        CacheStatsObj {
            entries: s.entries as u32,
            bytes: s.bytes as f64,
            hits: s.hits as f64,
            misses: s.misses as f64,
            hit_rate: s.hit_rate,
            evictions: s.evictions as f64,
        }
    }
}

#[napi(object)]
pub struct BuildInfoObj {
    pub version: String,
    pub target: String,
    pub aes_backend: String,
    pub polyval_backend: String,
}

#[napi(object)]
pub struct BuiltinEmbedderInfoObj {
    pub available: bool,
    pub installed: bool,
    pub name: Option<String>,
    pub dimensions: Option<u32>,
    pub cache_dir: Option<String>,
}

#[napi(object)]
pub struct FederatedHitObj {
    pub id: String,
    pub content: String,
    pub memory_type: String,
    pub score: f64,
    pub similarity: f64,
    pub importance: f64,
    pub agent: String,
    pub created_at: i64,
    pub key: Option<String>,
    pub epistemic: String,
    pub badge: String,
    pub refs: Vec<String>,
    pub metadata: Value,
    pub brain: String,
    pub brain_mode: String,
    pub lexical_fallback: bool,
}

#[napi(object)]
pub struct BrainRecallStatusObj {
    pub alias: String,
    pub mode: String,
    pub healthy: bool,
    pub hit_count: u32,
    pub degraded_lexical: bool,
    pub degraded_reason: Option<String>,
}

#[napi(object)]
pub struct FederatedRecallResultObj {
    pub hits: Vec<FederatedHitObj>,
    pub truncated: bool,
    pub brains: Vec<BrainRecallStatusObj>,
}

#[napi(object)]
pub struct BrainStatusObj {
    pub alias: String,
    pub mode: String,
    pub path: Option<String>,
    pub bound: Option<bool>,
    pub healthy: bool,
    pub degraded_reason: Option<String>,
    pub embedder_compatible: Option<bool>,
    pub count: Option<u32>,
    pub dimensions: Option<u32>,
    pub embedder: Option<String>,
}

#[napi(object)]
pub struct BrainSetStatusObj {
    pub primary: BrainStatusObj,
    pub attached: Vec<BrainStatusObj>,
}

// =========================================================================
// v0.28.0: Commit Deltas, Pinned Invariants, and Read-Only Policy Inspection
// =========================================================================

#[napi(object)]
pub struct CommitFactInput {
    pub content: String,
    pub memory_type: Option<String>,
    pub vector: Option<VectorInput>,
    pub key: Option<String>,
    pub agent_id: Option<String>,
    pub session_id: Option<String>,
    pub importance: Option<f64>,
    pub ttl_secs: Option<Either<i64, String>>,
    pub expires: Option<Either<i64, String>>,
    pub shared: Option<bool>,
    pub metadata: Option<Value>,
    pub visibility: Option<String>,
    pub as_of: Option<Either<i64, String>>,
    pub review_by: Option<Either<i64, String>>,
    pub refs: Option<Vec<String>>,
    pub links: Option<Vec<String>>,
    pub epistemic: Option<String>,
    pub source_thread: Option<String>,
    pub source_turns: Option<Vec<String>>,
    pub confirm: Option<bool>,
    pub confirmed_by: Option<String>,
    pub confirmed_via: Option<String>,
    pub pinned: Option<bool>,
    pub pin_scope: Option<String>,
}

#[napi(object)]
pub struct CommitEssenceOpInput {
    pub kind: String,
    pub thread: Option<String>,
    pub project: Option<bool>,
    pub section: Option<String>,
    pub id: Option<String>,
    pub text: Option<String>,
    pub refs: Option<Vec<String>>,
}

#[napi(object)]
#[derive(Default)]
pub struct CommitBatchInput {
    pub facts: Option<Vec<CommitFactInput>>,
    pub essence_ops: Option<Vec<CommitEssenceOpInput>>,
    pub turns: Option<Vec<ThreadTurnInput>>,
    pub thread_id: Option<String>,
    pub turn_policy: Option<String>,
    pub turn_policy_ttl: Option<i64>,
    pub event_id: Option<String>,
    pub commit_message: Option<String>,
    pub message: Option<String>,
    pub dry_run: Option<bool>,
}

fn either_i64_or_string_to_json(v: Either<i64, String>) -> Value {
    match v {
        Either::A(n) => Value::Number(n.into()),
        Either::B(s) => Value::String(s),
    }
}

pub fn parse_commit_batch_input(input: CommitBatchInput) -> Result<CommitBatch> {
    let mut batch = CommitBatch::default();

    if let Some(facts) = input.facts {
        for (i, f) in facts.into_iter().enumerate() {
            let ctx = format!("commitDeltas: facts[{i}]");
            let mt = parse_memory_type(f.memory_type.as_deref().unwrap_or("semantic"))?;
            let vec = extract_opt_vector(f.vector).unwrap_or_default();
            if f.ttl_secs.is_some() && f.expires.is_some() {
                return Err(invalid_err(format!(
                    "{ctx}: cannot set both 'ttlSecs' and 'expires'"
                )));
            }
            let ttl_secs = match (f.ttl_secs, f.expires) {
                (Some(v), None) => Some(
                    mnemo_engine::parse_ttl_value(
                        &ctx,
                        "ttlSecs",
                        &either_i64_or_string_to_json(v),
                    )
                    .map_err(to_napi)?,
                ),
                (None, Some(v)) => Some(
                    mnemo_engine::parse_ttl_value(
                        &ctx,
                        "expires",
                        &either_i64_or_string_to_json(v),
                    )
                    .map_err(to_napi)?,
                ),
                _ => None,
            };
            let as_of = match f.as_of {
                Some(v) => Some(
                    mnemo_engine::parse_timestamp_or_date(
                        &ctx,
                        "asOf",
                        &either_i64_or_string_to_json(v),
                    )
                    .map_err(to_napi)?,
                ),
                None => None,
            };
            let review_by = match f.review_by {
                Some(v) => Some(
                    mnemo_engine::parse_timestamp_or_date(
                        &ctx,
                        "reviewBy",
                        &either_i64_or_string_to_json(v),
                    )
                    .map_err(to_napi)?,
                ),
                None => None,
            };
            let mut mem = apply_memory_opts(
                Memory::new(f.content, mt, vec),
                f.importance,
                f.agent_id,
                f.session_id,
                ttl_secs,
                f.shared,
                f.metadata,
                f.visibility,
                as_of,
                review_by,
                f.refs,
                f.links,
                f.epistemic,
                f.confirm,
                f.pinned,
                f.pin_scope,
            )?;
            if let Some(st) = f.source_thread {
                mem.metadata
                    .insert(MNEMO_META_SOURCE_THREAD.into(), Value::String(st));
            }
            if let Some(turns_list) = f.source_turns {
                let cleaned: Vec<Value> = turns_list
                    .into_iter()
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .map(Value::String)
                    .collect();
                if !cleaned.is_empty() {
                    mem.metadata
                        .insert(MNEMO_META_SOURCE_TURNS.into(), Value::Array(cleaned));
                }
            }
            let mut km = KeyedMemory::new(mem, f.key);
            km.confirm = f.confirm.unwrap_or(false);
            km.confirmed_by = f.confirmed_by;
            km.confirmed_via = f.confirmed_via;
            batch.facts.push(km);
        }
    }

    if let Some(ops) = input.essence_ops {
        for op in ops {
            let kind = match op.kind.as_str() {
                "add" => EssenceOpKind::Add,
                "append_timeline" => EssenceOpKind::AppendTimeline,
                "update" => EssenceOpKind::Update,
                "resolve" => EssenceOpKind::Resolve,
                "remove" => EssenceOpKind::Remove,
                other => {
                    return Err(invalid_err(format!("essenceOps: unknown kind '{other}'")));
                }
            };
            let scope = match (op.thread, op.project.unwrap_or(false)) {
                (Some(t), false) => Some(EssenceScope::Thread(t)),
                (None, true) => Some(EssenceScope::Project),
                (None, false) => None,
                (Some(_), true) => {
                    return Err(invalid_err(
                        "essenceOps: cannot set both thread and project",
                    ));
                }
            };
            let section = match op.section {
                Some(s) => Some(parse_essence_section(&s)?),
                None => None,
            };
            let id = match op.id {
                Some(s) => Some(parse_ulid(&s)?),
                None => None,
            };
            batch.essence_ops.push(EssenceOp {
                kind,
                scope,
                section,
                id,
                text: op.text,
                refs: op.refs,
            });
        }
    }

    if let Some(turns) = input.turns {
        batch.turns = turns
            .into_iter()
            .map(ThreadTurnInput::into_engine)
            .collect();
    }
    batch.thread_id = input.thread_id;
    batch.turn_policy = match input.turn_policy.as_deref().unwrap_or("archive") {
        "archive" => TurnPolicy::Archive,
        "drop" => TurnPolicy::Drop,
        "expire_after" => {
            let ttl = input.turn_policy_ttl.ok_or_else(|| {
                invalid_err("turnPolicy='expire_after' requires turnPolicyTtl (seconds)")
            })?;
            TurnPolicy::ExpireAfter(ttl)
        }
        other => {
            return Err(invalid_err(format!("unknown turnPolicy '{other}'")));
        }
    };
    batch.event_id = input.event_id;
    batch.commit_message = input.commit_message.or(input.message);
    batch.dry_run = input.dry_run.unwrap_or(false);
    Ok(batch)
}

#[napi(object)]
pub struct CommitFactOutcomeObj {
    pub key: Option<String>,
    pub id: Option<String>,
    pub outcome: String,
    pub confirmed: bool,
}

impl From<CommitFactOutcome> for CommitFactOutcomeObj {
    fn from(o: CommitFactOutcome) -> Self {
        Self {
            key: o.key,
            id: o.id,
            outcome: o.outcome,
            confirmed: o.confirmed,
        }
    }
}

#[napi(object)]
pub struct CommitReportObj {
    pub facts_added: u32,
    pub facts_superseded: u32,
    pub facts_unchanged: u32,
    pub essence_ops_applied: u32,
    pub essence_ops_unchanged: u32,
    pub turns_added: u32,
    pub turns_skipped: u32,
    pub turns_truncated: u32,
    pub turns_chunked: u32,
    pub already_applied: bool,
    pub dry_run: bool,
    pub event_id: Option<String>,
    pub commit_message: Option<String>,
    pub event_digest: Option<String>,
    pub txn_id: Option<i64>,
    pub fact_outcomes: Vec<CommitFactOutcomeObj>,
}

impl From<CommitReport> for CommitReportObj {
    fn from(r: CommitReport) -> Self {
        Self {
            facts_added: r.facts_added as u32,
            facts_superseded: r.facts_superseded as u32,
            facts_unchanged: r.facts_unchanged as u32,
            essence_ops_applied: r.essence_ops_applied as u32,
            essence_ops_unchanged: r.essence_ops_unchanged as u32,
            turns_added: r.turns_added as u32,
            turns_skipped: r.turns_skipped as u32,
            turns_truncated: r.turns_truncated as u32,
            turns_chunked: r.turns_chunked as u32,
            already_applied: r.already_applied,
            dry_run: r.dry_run,
            event_id: r.event_id,
            commit_message: r.commit_message,
            event_digest: r.event_digest,
            txn_id: r.txn_id.map(|v| v as i64),
            fact_outcomes: r.fact_outcomes.into_iter().map(Into::into).collect(),
        }
    }
}

#[napi(object)]
#[derive(Default)]
pub struct PinnedOptions {
    pub scope: Option<String>,
    pub budget_bytes: Option<u32>,
    pub unlimited: Option<bool>,
    pub visibility: Option<Vec<String>>,
}

#[napi(object)]
pub struct PinnedItemObj {
    pub id: String,
    pub key: Option<String>,
    pub pin_scope: Option<String>,
    pub epistemic: String,
    pub content: String,
    pub refs: Vec<String>,
    pub updated_at: i64,
    pub rendered_bytes: u32,
}

impl From<PinnedItem> for PinnedItemObj {
    fn from(i: PinnedItem) -> Self {
        Self {
            id: i.id,
            key: i.key,
            pin_scope: i.pin_scope,
            epistemic: i.epistemic,
            content: i.content,
            refs: i.refs,
            updated_at: i.updated_at,
            rendered_bytes: i.rendered_bytes as u32,
        }
    }
}

#[napi(object)]
pub struct PinnedScopeSummaryObj {
    pub scope: Option<String>,
    pub count: u32,
    pub bytes: u32,
}

impl From<PinnedScopeSummary> for PinnedScopeSummaryObj {
    fn from(s: PinnedScopeSummary) -> Self {
        Self {
            scope: s.scope,
            count: s.count as u32,
            bytes: s.bytes as u32,
        }
    }
}

#[napi(object)]
pub struct PinnedReportObj {
    pub scope: Option<String>,
    pub items: Vec<PinnedItemObj>,
    pub total_bytes: u32,
    pub scopes: Vec<PinnedScopeSummaryObj>,
    pub rendered: String,
}

impl From<PinnedReport> for PinnedReportObj {
    fn from(r: PinnedReport) -> Self {
        Self {
            scope: r.scope,
            items: r.items.into_iter().map(Into::into).collect(),
            total_bytes: r.total_bytes as u32,
            scopes: r.scopes.into_iter().map(Into::into).collect(),
            rendered: r.rendered,
        }
    }
}

#[napi(object)]
pub struct PrivacyPolicyObj {
    pub secrets: String,
    pub pii: String,
    pub custom_mode: String,
    pub custom_patterns: Vec<String>,
    pub ignore: Vec<String>,
    pub protect_read_only: Vec<String>,
}

impl From<PrivacyPolicy> for PrivacyPolicyObj {
    fn from(p: PrivacyPolicy) -> Self {
        Self {
            secrets: p.secrets.as_str().to_string(),
            pii: p.pii.as_str().to_string(),
            custom_mode: p.custom_mode.as_str().to_string(),
            custom_patterns: p.custom_patterns,
            ignore: p.ignore,
            protect_read_only: p.protect_read_only,
        }
    }
}

#[napi(object)]
pub struct PolicyInspectionObj {
    pub policy: PrivacyPolicyObj,
    pub merge_conflict: bool,
}
