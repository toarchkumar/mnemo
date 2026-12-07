//! v0.22.0 step 1 (`REV-020.1`, `RB-021.4`, `RB-021.6`): sync transition core
//! and production SHA-256 / [`Memory`] projection.
//!
//! [`core`] holds the zero-dependency pure transition rules (compiled directly
//! by `mnemo/kani/` for CBMC verification). This module binds [`core::PureHasher`]
//! to production SHA-256 hashing and lossless projection to/from [`Memory`] so
//! property tests and sync replay share the exact rules of `store::merge::merge_core`.

pub mod core;
pub mod envelope;
pub mod folder;
pub mod state;

use std::cmp::Ordering;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use ulid::Ulid;

use crate::memory::{
    delivery, finding_status, is_caller_key, status as essence_status, task_status, Memory,
    MemoryType, Scope, HLC_PREV_KEEP, MESSAGE_ACKED, MNEMO_META_ACKED_AT, MNEMO_META_CATEGORY,
    MNEMO_META_DELIVERY, MNEMO_META_FINDING_ID, MNEMO_META_FIRST_HLC, MNEMO_META_HLC,
    MNEMO_META_HLC_PREV, MNEMO_META_HLC_SINCE, MNEMO_META_INVALID_AT, MNEMO_META_KEY,
    MNEMO_META_KIND, MNEMO_META_KIND_CLAIM, MNEMO_META_KIND_ESSENCE, MNEMO_META_KIND_FINDING,
    MNEMO_META_KIND_MESSAGE, MNEMO_META_KIND_PRESENCE, MNEMO_META_KIND_TASK,
    MNEMO_META_KIND_TOMBSTONE, MNEMO_META_KIND_TURN, MNEMO_META_MERGE_CONFLICT,
    MNEMO_META_MERGE_HEADS, MNEMO_META_MERGE_LINKED, MNEMO_META_MERGE_NAME,
    MNEMO_META_MERGE_SETTLED, MNEMO_META_MERGE_SOURCE, MNEMO_META_MERGE_STATUS_CONFLICT,
    MNEMO_META_MERGE_STATUS_HEADS, MNEMO_META_NS, MNEMO_META_OWNER, MNEMO_META_PART,
    MNEMO_META_READY_SEEN_BY, MNEMO_META_SEEN_BY, MNEMO_META_SLUG, MNEMO_META_STATUS,
    MNEMO_META_STATUS_HISTORY, MNEMO_META_SUPERSEDED_BY, MNEMO_META_SUPERSEDES, MNEMO_META_THREAD,
    MNEMO_META_TOMBSTONE_AFTER, MNEMO_META_TOMBSTONE_KEY, MNEMO_META_TOMBSTONE_OF,
    MNEMO_META_TOMBSTONE_OWNER, MNEMO_META_TOMBSTONE_SUPERSEDES, MNEMO_META_TOMBSTONE_THREAD,
    MNEMO_META_TOMBSTONE_TURN, MNEMO_META_TURN_ID, MNEMO_META_UPDATED_AT, MNEMO_META_VER,
    MNEMO_META_VISIBILITY,
};
use crate::veccol;

use self::core::{
    BigMap, BigSet, CoreKind, CoreRecord, CoreState, CoreStatus, DeliveryRank, Head, HistoryEntry,
    MergeLinked, OrdMap, OrdSet, PureHasher, TombstoneSupersedes, VisibilityTag,
};

/// Production payload carrying the base [`Memory`] template for lossless
/// projection back to [`Memory`].
#[derive(Clone, Debug)]
pub struct ProdPayload {
    /// Underlying memory template (all merge-managed metadata fields are
    /// overlaid from [`CoreRecord`] during [`core_to_memory`]).
    pub memory: Memory,
}

impl Default for ProdPayload {
    fn default() -> Self {
        Self {
            memory: Memory::new(String::new(), MemoryType::Semantic, Vec::new()),
        }
    }
}

impl PartialEq for ProdPayload {
    fn eq(&self, other: &Self) -> bool {
        record_bytes(&self.memory) == record_bytes(&other.memory)
    }
}

impl Eq for ProdPayload {}

impl PartialOrd for ProdPayload {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProdPayload {
    fn cmp(&self, other: &Self) -> Ordering {
        record_bytes(&self.memory).cmp(&record_bytes(&other.memory))
    }
}

/// Production [`PureHasher`] wired to SHA-256, MessagePack canonical bytes,
/// and fp16 vector rounding, matching `store::merge::merge_core` bit-for-bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProdHasher {
    /// Vector dimension for synthetic older-delete tombstones (`0` when no
    /// vectored records exist in either input).
    pub dims: usize,
}

impl ProdHasher {
    /// Construct a [`ProdHasher`] with the first non-zero vector dimension
    /// observed across `records`.
    pub fn from_memories(records: &[Memory]) -> Self {
        let dims = records
            .iter()
            .map(|m| m.vector.len())
            .find(|&n| n > 0)
            .unwrap_or(0);
        Self { dims }
    }
}

fn meta_str<'a>(m: &'a Memory, key: &str) -> Option<&'a str> {
    m.metadata.get(key).and_then(Value::as_str)
}

fn ulid_at(m: &Memory, key: &str) -> Option<u128> {
    meta_str(m, key)
        .and_then(|s| Ulid::from_string(s).ok())
        .map(|u| u.0)
}

fn is_manifest(m: &Memory) -> bool {
    m.metadata
        .get("topic")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("manifest"))
}

fn classify_kind(m: &Memory) -> CoreKind {
    match meta_str(m, MNEMO_META_KIND) {
        Some(MNEMO_META_KIND_TURN) => CoreKind::Turn,
        Some(MNEMO_META_KIND_ESSENCE) => CoreKind::Essence,
        Some(MNEMO_META_KIND_TASK) => CoreKind::Task,
        Some(MNEMO_META_KIND_FINDING) => CoreKind::Finding,
        Some(MNEMO_META_KIND_MESSAGE) => CoreKind::Message,
        Some(MNEMO_META_KIND_CLAIM | MNEMO_META_KIND_PRESENCE) => CoreKind::Local,
        Some(MNEMO_META_KIND_TOMBSTONE) => CoreKind::Tombstone,
        Some(_) => CoreKind::Engine,
        None if is_manifest(m) => CoreKind::Manifest,
        None => CoreKind::Fact,
    }
}

fn rounded(v: &[f32]) -> Vec<f32> {
    veccol::dequantize(&veccol::quantize(v).0)
}

fn visible_metadata(m: &Memory) -> Map<String, Value> {
    m.metadata
        .iter()
        .filter(|(k, _)| !k.starts_with(MNEMO_META_NS) || is_caller_key(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn memory_content_hash(m: &Memory) -> [u8; 32] {
    let mut h = Sha256::new();
    let put = |h: &mut Sha256, b: &[u8]| {
        h.update((b.len() as u64).to_le_bytes());
        h.update(b);
    };
    put(&mut h, m.content.as_bytes());
    put(&mut h, m.memory_type.as_str().as_bytes());
    put(&mut h, &m.importance.to_bits().to_le_bytes());
    let v: Vec<u8> = rounded(&m.vector)
        .iter()
        .flat_map(|x| x.to_bits().to_le_bytes())
        .collect();
    put(&mut h, &v);
    put(
        &mut h,
        &serde_json::to_vec(&visible_metadata(m)).unwrap_or_default(),
    );
    put(&mut h, format!("{:?}", m.scope).as_bytes());
    put(&mut h, m.agent_id.as_bytes());
    put(&mut h, format!("{:?}", m.ttl_secs).as_bytes());
    h.finalize().into()
}

fn record_bytes(m: &Memory) -> Vec<u8> {
    let mut c = m.clone();
    c.vector = rounded(&c.vector);
    c.accessed_at = 0;
    c.access_count = 0;
    rmp_serde::to_vec(&c).unwrap_or_default()
}

fn core_bytes(m: &Memory) -> Vec<u8> {
    let mut c = m.clone();
    c.metadata.remove(MNEMO_META_VER);
    c.metadata.remove(MNEMO_META_HLC_PREV);
    record_bytes(&c)
}

fn memory_version_hash(m: &Memory) -> u64 {
    let mut c = m.clone();
    c.metadata.remove(MNEMO_META_HLC_PREV);
    c.metadata.remove(MNEMO_META_VER);
    c.vector = rounded(&c.vector);
    c.accessed_at = 0;
    c.access_count = 0;
    let bytes = rmp_serde::to_vec(&c).unwrap_or_default();
    let d = Sha256::digest(&bytes);
    u64::from_be_bytes(d[..8].try_into().expect("8 bytes")) >> 2
}

fn same_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_f64() || y.is_f64() {
                x.is_f64()
                    && y.is_f64()
                    && x.as_f64().map(f64::to_bits) == y.as_f64().map(f64::to_bits)
            } else {
                x == y
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(l, r)| same_json(l, r))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((kl, l), (kr, r))| kl == kr && same_json(l, r))
        }
        _ => a == b,
    }
}

fn same_memory_fast(a: &Memory, b: &Memory) -> bool {
    a.id == b.id
        && a.created_at == b.created_at
        && a.memory_type == b.memory_type
        && a.importance.to_bits() == b.importance.to_bits()
        && a.scope == b.scope
        && a.ttl_secs == b.ttl_secs
        && a.agent_id == b.agent_id
        && a.session_id == b.session_id
        && a.content == b.content
        && a.vector.len() == b.vector.len()
        && a.vector
            .iter()
            .zip(&b.vector)
            .all(|(x, y)| x.to_bits() == y.to_bits())
        && a.metadata.len() == b.metadata.len()
        && a.metadata
            .iter()
            .zip(&b.metadata)
            .all(|((kx, x), (ky, y))| kx == ky && same_json(x, y))
}

fn set_or_remove(m: &mut Memory, key: &str, v: Option<Value>) {
    match v {
        Some(v) => {
            m.metadata.insert(key.into(), v);
        }
        None => {
            m.metadata.remove(key);
        }
    }
}

fn parse_status(s: &str) -> CoreStatus<String> {
    match s {
        essence_status::RESOLVED => CoreStatus::Resolved,
        task_status::DONE => CoreStatus::Done,
        task_status::QUEUED => CoreStatus::Queued,
        task_status::ACTIVE => CoreStatus::Active,
        finding_status::VERIFIED => CoreStatus::Verified,
        MESSAGE_ACKED => CoreStatus::Acked,
        other => CoreStatus::Other(other.to_string()),
    }
}

fn format_status(s: &CoreStatus<String>) -> &str {
    match s {
        CoreStatus::Resolved => essence_status::RESOLVED,
        CoreStatus::Done => task_status::DONE,
        CoreStatus::Queued => task_status::QUEUED,
        CoreStatus::Active => task_status::ACTIVE,
        CoreStatus::Verified => finding_status::VERIFIED,
        CoreStatus::Acked => MESSAGE_ACKED,
        CoreStatus::Other(v) => v.as_str(),
    }
}

/// Project a production [`Memory`] into a [`CoreRecord<ProdHasher>`].
pub fn memory_to_core(m: &Memory) -> CoreRecord<ProdHasher> {
    let kind = classify_kind(m);
    let mut rec = CoreRecord::minimal(
        m.id.0,
        kind,
        m.created_at,
        ProdPayload { memory: m.clone() },
    );
    rec.accessed_at = m.accessed_at;
    rec.access_count = m.access_count as u64;
    rec.ttl_secs = m.ttl_secs;

    rec.hlc = m.metadata.get(MNEMO_META_HLC).and_then(Value::as_u64);
    rec.first_hlc = m.metadata.get(MNEMO_META_FIRST_HLC).and_then(Value::as_u64);
    rec.updated_at = m
        .metadata
        .get(MNEMO_META_UPDATED_AT)
        .and_then(Value::as_i64);
    rec.ver = m.metadata.get(MNEMO_META_VER).and_then(Value::as_u64);
    if let Some(arr) = m
        .metadata
        .get(MNEMO_META_HLC_PREV)
        .and_then(Value::as_array)
    {
        for p in arr {
            if let Some(pair) = p.as_array() {
                if let (Some(s), Some(v)) = (
                    pair.first().and_then(Value::as_u64),
                    pair.get(1).and_then(Value::as_u64),
                ) {
                    rec.hlc_prev.insert((s, v));
                }
            }
        }
    }

    if let Some(k) = meta_str(m, MNEMO_META_KEY) {
        let owner = match m.scope {
            Scope::Private => Some(m.agent_id.clone()),
            Scope::Shared => None,
        };
        rec.slot = Some((owner, k.to_string()));
    }
    rec.supersedes = ulid_at(m, MNEMO_META_SUPERSEDES);
    rec.superseded_by = ulid_at(m, MNEMO_META_SUPERSEDED_BY);
    rec.invalid_at = m
        .metadata
        .get(MNEMO_META_INVALID_AT)
        .and_then(Value::as_i64);
    rec.merge_linked = match m.metadata.get(MNEMO_META_MERGE_LINKED) {
        None => MergeLinked::Absent,
        Some(v) => match v.as_str().and_then(|s| Ulid::from_string(s).ok()) {
            Some(u) => MergeLinked::LinkedTo(u.0),
            None => MergeLinked::UnlinkedNull,
        },
    };
    rec.merge_settled = m.metadata.contains_key(MNEMO_META_MERGE_SETTLED);

    rec.merge_conflict = m.metadata.contains_key(MNEMO_META_MERGE_CONFLICT);
    rec.merge_source = ulid_at(m, MNEMO_META_MERGE_SOURCE);
    if let Some(arr) = m
        .metadata
        .get(MNEMO_META_MERGE_HEADS)
        .and_then(Value::as_array)
    {
        for e in arr {
            if let Some(t) = e.as_array() {
                if let (Some(a), Some(b), Some(c)) = (
                    t.first().and_then(Value::as_u64),
                    t.get(1).and_then(Value::as_u64),
                    t.get(2).and_then(Value::as_u64),
                ) {
                    rec.merge_heads.insert((a, b, c));
                }
            }
        }
    }
    rec.merge_status_conflict = m.metadata.contains_key(MNEMO_META_MERGE_STATUS_CONFLICT);
    if let Some(arr) = m
        .metadata
        .get(MNEMO_META_MERGE_STATUS_HEADS)
        .and_then(Value::as_array)
    {
        let hist_keys: Vec<(i64, Vec<u8>)> = m
            .metadata
            .get(MNEMO_META_STATUS_HISTORY)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|e| {
                (
                    e.get("at").and_then(Value::as_i64).unwrap_or(0),
                    serde_json::to_vec(e).unwrap_or_default(),
                )
            })
            .collect();
        for e in arr {
            if let Some(t) = e.as_array() {
                if let (Some(a), Some(b), Some(st)) = (
                    t.first().and_then(Value::as_u64),
                    t.get(1).and_then(Value::as_u64),
                    t.get(2).and_then(Value::as_str),
                ) {
                    let mut ch = self::core::OrdSet::new();
                    if let Some(idxs) = t.get(3).and_then(Value::as_array) {
                        for idx in idxs {
                            if let Some(key) = idx.as_u64().and_then(|i| hist_keys.get(i as usize))
                            {
                                ch.insert(key.clone());
                            }
                        }
                    }
                    rec.merge_status_heads
                        .insert((a, b), (parse_status(st), ch));
                }
            }
        }
    }

    rec.tombstone_of = ulid_at(m, MNEMO_META_TOMBSTONE_OF);
    if let Some(key) = meta_str(m, MNEMO_META_TOMBSTONE_KEY) {
        let owner = meta_str(m, MNEMO_META_TOMBSTONE_OWNER).map(str::to_string);
        rec.tombstone_key = Some((owner, key.to_string()));
    }
    if let (Some(th), Some(tu)) = (
        meta_str(m, MNEMO_META_TOMBSTONE_THREAD),
        meta_str(m, MNEMO_META_TOMBSTONE_TURN),
    ) {
        rec.tombstone_thread_turn = Some((th.to_string(), tu.to_string()));
    }
    rec.tombstone_supersedes = match m.metadata.get(MNEMO_META_TOMBSTONE_SUPERSEDES) {
        None => TombstoneSupersedes::Absent,
        Some(v) => match v.as_str().and_then(|s| Ulid::from_string(s).ok()) {
            Some(u) => TombstoneSupersedes::Target(u.0),
            None => TombstoneSupersedes::NoneNull,
        },
    };
    rec.tombstone_after = ulid_at(m, MNEMO_META_TOMBSTONE_AFTER);

    if let (Some(th), Some(tu)) = (
        meta_str(m, MNEMO_META_THREAD),
        meta_str(m, MNEMO_META_TURN_ID),
    ) {
        rec.turn = Some((th.to_string(), tu.to_string()));
    }
    rec.part = m
        .metadata
        .get(MNEMO_META_PART)
        .and_then(Value::as_u64)
        .unwrap_or(0);

    rec.status = meta_str(m, MNEMO_META_STATUS).map(parse_status);
    rec.has_status_history = m.metadata.contains_key(MNEMO_META_STATUS_HISTORY);
    if let Some(arr) = m
        .metadata
        .get(MNEMO_META_STATUS_HISTORY)
        .and_then(Value::as_array)
    {
        for e in arr {
            let at = e.get("at").and_then(Value::as_i64).unwrap_or(0);
            let tag = serde_json::to_vec(e).unwrap_or_default();
            let changes_status = e.get("from") != e.get("to");
            let to_active_by = if e.get("to").and_then(Value::as_str) == Some(task_status::ACTIVE) {
                e.get("by").and_then(Value::as_str).map(str::to_string)
            } else {
                None
            };
            self::core::PureList::push(
                &mut rec.status_history,
                HistoryEntry {
                    at,
                    tag,
                    changes_status,
                    to_active_by,
                },
            );
        }
    }

    rec.name = match kind {
        CoreKind::Task => meta_str(m, MNEMO_META_SLUG).map(str::to_string),
        CoreKind::Finding => meta_str(m, MNEMO_META_FINDING_ID).map(str::to_string),
        _ => None,
    };
    rec.merge_name = meta_str(m, MNEMO_META_MERGE_NAME).map(str::to_string);
    rec.owner = meta_str(m, MNEMO_META_OWNER).map(str::to_string);
    rec.is_security_finding =
        kind == CoreKind::Finding && meta_str(m, MNEMO_META_CATEGORY) == Some("SECURITY");
    rec.visibility = match meta_str(m, MNEMO_META_VISIBILITY) {
        Some("private") => Some(VisibilityTag::Private),
        Some("team") => Some(VisibilityTag::Team),
        Some("public") => Some(VisibilityTag::Public),
        _ => None,
    };
    rec.delivery = match meta_str(m, MNEMO_META_DELIVERY) {
        Some(delivery::DONE) => DeliveryRank::Done,
        Some(delivery::SEEN) => DeliveryRank::Seen,
        Some(delivery::DELIVERED) => DeliveryRank::Delivered,
        Some(delivery::SENT) => DeliveryRank::Sent,
        _ => DeliveryRank::None,
    };
    for (key, target) in [
        (MNEMO_META_SEEN_BY, &mut rec.seen_by),
        (MNEMO_META_READY_SEEN_BY, &mut rec.ready_seen_by),
    ] {
        if let Some(arr) = m.metadata.get(key).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    target.insert(s.to_string());
                }
            }
        }
    }
    rec.acked_at = m.metadata.get(MNEMO_META_ACKED_AT).and_then(Value::as_i64);
    rec.prunable_message = kind == CoreKind::Message;
    rec.hlc_since = m.metadata.get(MNEMO_META_HLC_SINCE).and_then(Value::as_u64);

    rec
}

/// Reconstruct a production [`Memory`] from a [`CoreRecord<ProdHasher>`],
/// preserving every merge-managed metadata field verbatim.
pub fn core_to_memory(rec: &CoreRecord<ProdHasher>) -> Memory {
    let mut m = rec.payload.memory.clone();
    m.id = Ulid(rec.id);
    m.created_at = rec.created_at;
    m.accessed_at = rec.accessed_at;
    m.access_count = rec.access_count as u32;
    m.ttl_secs = rec.ttl_secs;

    if rec.kind == CoreKind::Tombstone && !m.metadata.contains_key(MNEMO_META_KIND) {
        m.metadata.insert(
            MNEMO_META_KIND.into(),
            Value::String(MNEMO_META_KIND_TOMBSTONE.into()),
        );
    }
    if let Some(t) = rec.tombstone_of {
        m.metadata.insert(
            MNEMO_META_TOMBSTONE_OF.into(),
            Value::String(Ulid(t).to_string()),
        );
    }

    set_or_remove(&mut m, MNEMO_META_HLC, rec.hlc.map(Value::from));
    set_or_remove(&mut m, MNEMO_META_FIRST_HLC, rec.first_hlc.map(Value::from));
    set_or_remove(
        &mut m,
        MNEMO_META_UPDATED_AT,
        rec.updated_at.map(Value::from),
    );
    set_or_remove(&mut m, MNEMO_META_VER, rec.ver.map(Value::from));
    if rec.hlc_prev.is_empty() {
        m.metadata.remove(MNEMO_META_HLC_PREV);
    } else {
        let keep: Vec<Value> = rec
            .hlc_prev
            .iter()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .take(HLC_PREV_KEEP)
            .map(|&(s, v)| Value::Array(vec![Value::from(s), Value::from(v)]))
            .collect();
        m.metadata
            .insert(MNEMO_META_HLC_PREV.into(), Value::Array(keep));
    }

    if rec.slot.is_none() {
        m.metadata.remove(MNEMO_META_KEY);
    }
    set_or_remove(
        &mut m,
        MNEMO_META_SUPERSEDES,
        rec.supersedes.map(|u| Value::String(Ulid(u).to_string())),
    );
    set_or_remove(
        &mut m,
        MNEMO_META_SUPERSEDED_BY,
        rec.superseded_by
            .map(|u| Value::String(Ulid(u).to_string())),
    );
    set_or_remove(
        &mut m,
        MNEMO_META_INVALID_AT,
        rec.invalid_at.map(Value::from),
    );
    let linked = match rec.merge_linked {
        MergeLinked::Absent => None,
        MergeLinked::UnlinkedNull => Some(Value::Null),
        MergeLinked::LinkedTo(u) => Some(Value::String(Ulid(u).to_string())),
    };
    set_or_remove(&mut m, MNEMO_META_MERGE_LINKED, linked);

    set_or_remove(
        &mut m,
        MNEMO_META_MERGE_CONFLICT,
        rec.merge_conflict.then_some(Value::Bool(true)),
    );
    set_or_remove(
        &mut m,
        MNEMO_META_MERGE_SOURCE,
        rec.merge_source.map(|u| Value::String(Ulid(u).to_string())),
    );
    let heads_val = (!rec.merge_heads.is_empty()).then(|| {
        Value::Array(
            rec.merge_heads
                .iter()
                .map(|h: &Head<ProdHasher>| Value::Array(vec![h.0.into(), h.1.into(), h.2.into()]))
                .collect(),
        )
    });
    set_or_remove(&mut m, MNEMO_META_MERGE_HEADS, heads_val);
    set_or_remove(
        &mut m,
        MNEMO_META_MERGE_STATUS_CONFLICT,
        rec.merge_status_conflict.then_some(Value::Bool(true)),
    );
    let sh_val = (!rec.merge_status_heads.is_empty()).then(|| {
        let idx_of: std::collections::BTreeMap<(i64, &[u8]), usize> = rec
            .status_history
            .iter()
            .enumerate()
            .map(|(i, e)| ((e.at, e.tag.as_slice()), i))
            .collect();
        Value::Array(
            rec.merge_status_heads
                .iter()
                .map(|((s, v), (st, ch))| {
                    let mut idxs: Vec<usize> = ch
                        .iter()
                        .filter_map(|(at, tag)| idx_of.get(&(*at, tag.as_slice())).copied())
                        .collect();
                    idxs.sort_unstable();
                    idxs.dedup();
                    Value::Array(vec![
                        (*s).into(),
                        (*v).into(),
                        Value::String(format_status(st).to_string()),
                        Value::Array(idxs.into_iter().map(|i| Value::from(i as u64)).collect()),
                    ])
                })
                .collect(),
        )
    });
    set_or_remove(&mut m, MNEMO_META_MERGE_STATUS_HEADS, sh_val);

    if matches!(
        rec.kind,
        CoreKind::Essence | CoreKind::Task | CoreKind::Finding | CoreKind::Message
    ) {
        set_or_remove(
            &mut m,
            MNEMO_META_STATUS,
            rec.status
                .as_ref()
                .map(|s| Value::String(format_status(s).to_string())),
        );
        if rec.has_status_history || !rec.status_history.is_empty() {
            let entries: Vec<Value> = rec
                .status_history
                .iter()
                .filter_map(|e| serde_json::from_slice(&e.tag).ok())
                .collect();
            m.metadata
                .insert(MNEMO_META_STATUS_HISTORY.into(), Value::Array(entries));
        } else {
            m.metadata.remove(MNEMO_META_STATUS_HISTORY);
        }
    }

    match rec.kind {
        CoreKind::Task => {
            set_or_remove(&mut m, MNEMO_META_SLUG, rec.name.clone().map(Value::String));
            set_or_remove(
                &mut m,
                MNEMO_META_OWNER,
                rec.owner.clone().map(Value::String),
            );
        }
        CoreKind::Finding => {
            set_or_remove(
                &mut m,
                MNEMO_META_FINDING_ID,
                rec.name.clone().map(Value::String),
            );
            if rec.is_security_finding {
                if let Some(vis) = rec.visibility {
                    let s = match vis {
                        VisibilityTag::Private => "private",
                        VisibilityTag::Team => "team",
                        VisibilityTag::Public => "public",
                    };
                    m.metadata
                        .insert(MNEMO_META_VISIBILITY.into(), Value::String(s.into()));
                }
            }
        }
        CoreKind::Message => {
            let d = match rec.delivery {
                DeliveryRank::Done => Some(Value::String(delivery::DONE.into())),
                DeliveryRank::Seen => Some(Value::String(delivery::SEEN.into())),
                DeliveryRank::Delivered => Some(Value::String(delivery::DELIVERED.into())),
                DeliveryRank::Sent => Some(Value::String(delivery::SENT.into())),
                DeliveryRank::None => None,
            };
            set_or_remove(&mut m, MNEMO_META_DELIVERY, d);
            for (key, set) in [
                (MNEMO_META_SEEN_BY, &rec.seen_by),
                (MNEMO_META_READY_SEEN_BY, &rec.ready_seen_by),
            ] {
                let v = (!set.is_empty())
                    .then(|| Value::Array(set.iter().cloned().map(Value::String).collect()));
                set_or_remove(&mut m, key, v);
            }
            set_or_remove(&mut m, MNEMO_META_ACKED_AT, rec.acked_at.map(Value::from));
        }
        CoreKind::Manifest => {
            set_or_remove(&mut m, MNEMO_META_HLC_SINCE, rec.hlc_since.map(Value::from));
        }
        _ => {}
    }

    set_or_remove(
        &mut m,
        MNEMO_META_MERGE_NAME,
        rec.merge_name.clone().map(Value::String),
    );

    m
}

/// Convert a production `(records, deleted)` merge input into a
/// [`CoreState<ProdHasher>`].
pub fn state_from_memories(records: &[Memory], deleted: &[Ulid]) -> CoreState<ProdHasher> {
    let mut map: BigMap<ProdHasher, u128, CoreRecord<ProdHasher>> = OrdMap::new();
    let mut has_dims = false;
    for m in records {
        if !m.vector.is_empty() {
            has_dims = true;
        }
        map.insert(m.id.0, memory_to_core(m));
    }
    let mut del: BigSet<ProdHasher, u128> = OrdSet::new();
    for u in deleted {
        del.insert(u.0);
    }
    CoreState {
        records: map,
        deleted: del,
        has_dims,
    }
}

/// Convert a [`CoreState<ProdHasher>`] back into production [`Memory`] records
/// in ascending id order.
pub fn memories_from_state(state: &CoreState<ProdHasher>) -> Vec<Memory> {
    state.records.values().map(core_to_memory).collect()
}

impl PureHasher for ProdHasher {
    type Id = u128;
    type Stamp = u64;
    type Ver = u64;
    type GroupHash = u64;
    type Time = i64;
    type Count = u64;
    type Part = u64;
    type Digest = [u8; 32];
    type Payload = ProdPayload;
    type Slot = (Option<String>, String);
    type Turn = (String, String);
    type Name = String;
    type Agent = String;
    type HistoryTag = Vec<u8>;
    type ExtraStatus = String;
    type TinyList<T: Default + Clone + std::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
        Vec<T>;
    type StatusHeadsList<T: Default + Clone + std::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
        Vec<T>;
    type SmallList<T: Default + Clone + std::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> =
        Vec<T>;
    type BigList<T: Default + Clone + std::fmt::Debug + PartialEq + Eq + PartialOrd + Ord> = Vec<T>;

    fn id_timestamp_ms(&self, id: u128) -> u64 {
        (id >> 80) as u64
    }

    fn id_created_secs(&self, id: u128) -> i64 {
        ((id >> 80) as u64 / 1000) as i64
    }

    fn stamp_from_secs(&self, s: i64) -> u64 {
        s.max(0) as u64 * 1000
    }

    fn secs_from_stamp(&self, ms: u64) -> i64 {
        (ms / 1000) as i64
    }

    fn is_expired(&self, created_at: i64, ttl: i64, now_ms: u64) -> bool {
        (now_ms / 1000) as i64 - created_at >= ttl
    }

    fn is_prunable_acked(&self, acked_at: i64, now_ms: u64) -> bool {
        (now_ms / 1000) as i64 - acked_at > core::MESSAGE_ACKED_KEEP_SECS
    }

    fn ver_is_merged(&self, v: u64) -> bool {
        v & core::VER_MERGED != 0
    }

    fn ver_mark_merged(&self, v: u64) -> u64 {
        v | core::VER_MERGED
    }

    fn ver_clear_merged(&self, v: u64) -> u64 {
        v & !core::VER_MERGED
    }

    fn content_hash(&self, rec: &CoreRecord<Self>) -> Self::Digest {
        memory_content_hash(&core_to_memory(rec))
    }

    fn group_hash(&self, rec: &CoreRecord<Self>) -> u64 {
        let m = core_to_memory(rec);
        let h: [u8; 32] = match rec.kind {
            CoreKind::Essence | CoreKind::Task | CoreKind::Finding => {
                Sha256::digest(m.content.as_bytes()).into()
            }
            _ => memory_content_hash(&m),
        };
        u64::from_be_bytes(h[..8].try_into().expect("8 bytes")) >> 2
    }

    fn copy_id(&self, source: u128, digest: &Self::Digest) -> u128 {
        let mut h = Sha256::new();
        h.update(b"mnemo merge copy");
        h.update(source.to_be_bytes());
        h.update(digest);
        let d = h.finalize();
        let mut low = [0u8; 16];
        low[6..].copy_from_slice(&d[..10]);
        let low = u128::from_be_bytes(low);
        (source & !((1u128 << 80) - 1)) | low
    }

    fn older_delete_id(&self, target: u128) -> u128 {
        let mut h = Sha256::new();
        h.update(b"mnemo merge older delete");
        h.update(target.to_be_bytes());
        let d = h.finalize();
        let mut low = [0u8; 16];
        low[6..].copy_from_slice(&d[..10]);
        (target & !((1u128 << 80) - 1)) | u128::from_be_bytes(low)
    }

    fn version_hash(&self, rec: &CoreRecord<Self>) -> u64 {
        memory_version_hash(&core_to_memory(rec))
    }

    fn core_cmp(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> Ordering {
        core_bytes(&core_to_memory(a)).cmp(&core_bytes(&core_to_memory(b)))
    }

    fn same_record(&self, a: &CoreRecord<Self>, b: &CoreRecord<Self>) -> bool {
        let (ma, mb) = (core_to_memory(a), core_to_memory(b));
        same_memory_fast(&ma, &mb) || record_bytes(&ma) == record_bytes(&mb)
    }

    fn merge_rename(&self, canon: &Self::Name, n: u32) -> Self::Name {
        format!("{canon}-merge-{n}")
    }

    fn empty_tombstone_payload(&self) -> Self::Payload {
        let dims = self.dims.max(1);
        let mut m = Memory::new(
            String::new(),
            MemoryType::Working,
            vec![1.0 / (dims as f32).sqrt(); dims],
        )
        .with_scope(Scope::Shared);
        m.metadata = Map::new();
        ProdPayload { memory: m }
    }

    fn copy_payload(&self, cand: &Self::Payload) -> Self::Payload {
        let mut m = cand.memory.clone();
        m.vector = rounded(&m.vector);
        m.metadata = visible_metadata(&cand.memory);
        ProdPayload { memory: m }
    }
}
