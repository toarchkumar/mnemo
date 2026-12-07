//! v0.22.0 step 1 (`REV-020.1`, `RB-021.4`, `RB-021.6`, `decision.merge-no-rush`):
//! 2,048-case property tests for the zero-dependency pure transition core
//! (`mnemo_engine::sync::core`) using the production SHA-256 [`ProdHasher`]
//! projection, cross-checked directly against live `store::merge::merge_core`
//! (`Mnemo::__merge_records_for_testing`).
//!
//! Complements the bounded Kani formal proofs in `mnemo/kani/` with larger
//! states, real SHA-256/MessagePack hashing, real ULIDs, all record kinds
//! (facts, keyed slots, multi-part turns, essence, tasks, findings, messages,
//! tombstones, older-build unstamped records, older-build in-place superseded
//! marks, and markerless deletes), and real `Mnemo` file-level records.

use std::collections::{BTreeMap, BTreeSet};

use mnemo_engine::sync::core::{
    apply_envelope, export_envelope, merge_states, normalize, pristine_copy, split_envelopes,
};
use mnemo_engine::sync::{memories_from_state, state_from_memories, ProdHasher};
use mnemo_engine::{
    EssenceScope, EssenceSection, KdfParams, Memory, MemoryPatch, MemoryType, Mnemo, MnemoConfig,
    Scope, TaskSpec, Ulid,
};
use proptest::prelude::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const PW: &str = "proptest-sync-core-pw";
const BASE_MS: u64 = 1_750_000_000_000;
const NOW_MS: u64 = BASE_MS + 60_000;

fn vec4(seed: u32) -> Vec<f32> {
    let x = seed as f32;
    vec![1.0 + (x * 0.37).sin(), (x * 0.11).cos(), 0.5, 0.25]
}

fn ulid(ms: u64, rand: u128) -> Ulid {
    Ulid(((ms as u128) << 80) | (rand & ((1u128 << 80) - 1)))
}

fn memory_version_hash_for_write(m: &Memory) -> u64 {
    // Match `store::records::version_hash` via `ProdHasher::version_hash`.
    let h = ProdHasher { dims: 4 };
    let rec = mnemo_engine::sync::memory_to_core(m);
    mnemo_engine::sync::core::PureHasher::version_hash(&h, &rec)
}

fn stamp_new_memory(m: &mut Memory, hlc_ms: u64) {
    m.metadata.insert("_mnemo.hlc".into(), json!(hlc_ms));
    if m.metadata.contains_key("_mnemo.key") && !m.metadata.contains_key("_mnemo.first_hlc") {
        m.metadata.insert("_mnemo.first_hlc".into(), json!(hlc_ms));
    }
    let vh = memory_version_hash_for_write(m);
    m.metadata.insert("_mnemo.ver".into(), json!(vh));
}

fn push_prev_entry(m: &mut Memory, stamp: u64, ver: u64) {
    if ver & mnemo_engine::sync::core::VER_MERGED != 0 {
        return;
    }
    let mut pairs: BTreeSet<(u64, u64)> = m
        .metadata
        .get("_mnemo.hlc_prev")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let a = e.as_array()?;
                    Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?))
                })
                .collect()
        })
        .unwrap_or_default();
    pairs.insert((stamp, ver));
    let keep: Vec<Value> = pairs
        .into_iter()
        .rev()
        .take(mnemo_engine::sync::core::HLC_PREV_KEEP)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|(s, v)| json!([s, v]))
        .collect();
    if !keep.is_empty() {
        m.metadata
            .insert("_mnemo.hlc_prev".into(), Value::Array(keep));
    }
}

fn record_own_prev(m: &mut Memory) {
    let hlc = m.metadata.get("_mnemo.hlc").and_then(Value::as_u64);
    let ver = m.metadata.get("_mnemo.ver").and_then(Value::as_u64);
    match (hlc, ver) {
        (Some(s), Some(v)) => push_prev_entry(m, s, v),
        _ => {
            let s = hlc.unwrap_or_else(|| {
                let u = m
                    .metadata
                    .get("_mnemo.updated_at")
                    .and_then(Value::as_i64)
                    .map(|s| s.max(0) as u64 * 1000)
                    .unwrap_or(0);
                let c = m.created_at.max(0) as u64 * 1000;
                u.max(c)
            });
            let v = ver.unwrap_or_else(|| memory_version_hash_for_write(m));
            push_prev_entry(m, s, v);
        }
    }
    let heads: Vec<(u64, u64)> = m
        .metadata
        .get("_mnemo.merge_heads")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let a = e.as_array()?;
                    Some((a.first()?.as_u64()?, a.get(1)?.as_u64()?))
                })
                .collect()
        })
        .unwrap_or_default();
    for (hs, hv) in heads {
        push_prev_entry(m, hs, hv);
    }
}

#[derive(Clone, Debug)]
struct MemReplica {
    records: BTreeMap<Ulid, Memory>,
    deleted: BTreeSet<Ulid>,
}

impl MemReplica {
    fn base() -> Self {
        let mut records = BTreeMap::new();
        // 3 base unkeyed facts (2 stamped, 1 unstamped older-build)
        for i in 0..3u64 {
            let id = ulid(BASE_MS, 1 + i as u128);
            let mut m = Memory::new(
                format!("base-fact-{i}"),
                MemoryType::Semantic,
                vec4(i as u32),
            )
            .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            if i < 2 {
                stamp_new_memory(&mut m, BASE_MS + i);
            }
            records.insert(id, m);
        }
        // 2 keyed facts on slots k0 and k1
        for slot in 0..2u64 {
            let id = ulid(BASE_MS, 10 + slot as u128);
            let mut m = Memory::new(
                format!("keyed-init-{slot}"),
                MemoryType::Semantic,
                vec4(10 + slot as u32),
            )
            .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata
                .insert("_mnemo.key".into(), json!(format!("k{slot}")));
            stamp_new_memory(&mut m, BASE_MS + 10 + slot);
            records.insert(id, m);
        }
        // 1 essence item
        {
            let id = ulid(BASE_MS, 20);
            let mut m = Memory::new("essence-init", MemoryType::Semantic, vec4(20))
                .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("essence"));
            m.metadata.insert("_mnemo.status".into(), json!("open"));
            stamp_new_memory(&mut m, BASE_MS + 20);
            records.insert(id, m);
        }
        // 1 task
        {
            let id = ulid(BASE_MS, 30);
            let mut m =
                Memory::new("task-init", MemoryType::Semantic, vec4(30)).with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("task"));
            m.metadata.insert("_mnemo.slug".into(), json!("t0"));
            m.metadata.insert("_mnemo.status".into(), json!("queued"));
            stamp_new_memory(&mut m, BASE_MS + 30);
            records.insert(id, m);
        }
        // 1 security finding
        {
            let id = ulid(BASE_MS, 40);
            let mut m = Memory::new("finding-init", MemoryType::Semantic, vec4(40))
                .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("finding"));
            m.metadata
                .insert("_mnemo.finding_id".into(), json!("RB-001.1"));
            m.metadata
                .insert("_mnemo.category".into(), json!("SECURITY"));
            m.metadata
                .insert("_mnemo.visibility".into(), json!("private"));
            m.metadata.insert("_mnemo.status".into(), json!("open"));
            stamp_new_memory(&mut m, BASE_MS + 40);
            records.insert(id, m);
        }
        // 1 message
        {
            let id = ulid(BASE_MS, 50);
            let mut m =
                Memory::new("msg-init", MemoryType::Semantic, vec4(50)).with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (BASE_MS / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("message"));
            m.metadata
                .insert("_mnemo.delivery".into(), json!("delivered"));
            m.metadata.insert("_mnemo.status".into(), json!("open"));
            stamp_new_memory(&mut m, BASE_MS + 50);
            records.insert(id, m);
        }
        Self {
            records,
            deleted: BTreeSet::new(),
        }
    }

    fn as_vecs(&self) -> (Vec<Memory>, Vec<Ulid>) {
        (
            self.records.values().cloned().collect(),
            self.deleted.iter().copied().collect(),
        )
    }

    fn to_core(&self) -> mnemo_engine::sync::core::CoreState<ProdHasher> {
        let (recs, dels) = self.as_vecs();
        state_from_memories(&recs, &dels)
    }
}

#[derive(Clone, Debug)]
enum SynOp {
    EditFact {
        target: u8,
        val: u8,
    },
    AddFact {
        val: u8,
        unstamped: bool,
    },
    WriteKeyed {
        slot: u8,
        val: u8,
        settle: bool,
        older_mark: bool,
    },
    DeleteFact {
        target: u8,
        markerless: bool,
    },
    DeleteKeyedHead {
        slot: u8,
    },
    EditEssence {
        val: u8,
        resolve: bool,
    },
    TaskStep {
        to_status: u8,
        agent: u8,
    },
    FindingVerify {
        val: u8,
    },
    AddSameNameTask {
        slug: u8,
        val: u8,
    },
    MsgProgress {
        agent: u8,
        ack: bool,
    },
    WriteTurnPart {
        turn: u8,
        part: u8,
        val: u8,
    },
    DeleteTurn {
        turn: u8,
    },
}

fn syn_op_strategy() -> impl Strategy<Value = SynOp> {
    prop_oneof![
        (0u8..3, 0u8..6).prop_map(|(target, val)| SynOp::EditFact { target, val }),
        (0u8..6, any::<bool>()).prop_map(|(val, unstamped)| SynOp::AddFact { val, unstamped }),
        (0u8..2, 0u8..6, any::<bool>(), any::<bool>()).prop_map(
            |(slot, val, settle, older_mark)| SynOp::WriteKeyed {
                slot,
                val,
                settle,
                older_mark,
            }
        ),
        (0u8..3, any::<bool>())
            .prop_map(|(target, markerless)| SynOp::DeleteFact { target, markerless }),
        (0u8..2).prop_map(|slot| SynOp::DeleteKeyedHead { slot }),
        (0u8..6, any::<bool>()).prop_map(|(val, resolve)| SynOp::EditEssence { val, resolve }),
        (0u8..4, 0u8..3).prop_map(|(to_status, agent)| SynOp::TaskStep { to_status, agent }),
        (0u8..4).prop_map(|val| SynOp::FindingVerify { val }),
        (0u8..2, 0u8..4).prop_map(|(slug, val)| SynOp::AddSameNameTask { slug, val }),
        (0u8..3, any::<bool>()).prop_map(|(agent, ack)| SynOp::MsgProgress { agent, ack }),
        (0u8..2, 0u8..3, 0u8..4).prop_map(|(turn, part, val)| SynOp::WriteTurnPart {
            turn,
            part,
            val,
        }),
        (0u8..2).prop_map(|turn| SynOp::DeleteTurn { turn }),
    ]
}

fn apply_syn_op(
    rep: &mut MemReplica,
    op: &SynOp,
    replica_id: u64,
    step: u64,
    clock_offset_ms: i64,
) {
    let raw_ms = (BASE_MS as i64 + 100 + clock_offset_ms + (step as i64) * 10).max(1) as u64;
    // Guarantee causal monotonicity past any existing stamp in `rep`.
    let max_seen = rep
        .records
        .values()
        .filter_map(|m| m.metadata.get("_mnemo.hlc").and_then(Value::as_u64))
        .max()
        .unwrap_or(BASE_MS);
    let hlc = raw_ms.max(max_seen + 1);
    let unique_rand = ((replica_id as u128) << 40) | ((step as u128) << 16) | 0xA5;

    match *op {
        SynOp::EditFact { target, val } => {
            let id = ulid(BASE_MS, 1 + (target as u128 % 3));
            if let Some(m) = rep.records.get_mut(&id) {
                record_own_prev(m);
                m.content = format!("fact-v{val}-r{replica_id}-s{step}");
                m.metadata.remove("_mnemo.merge_heads");
                m.metadata.remove("_mnemo.merge_conflict");
                m.metadata
                    .insert("_mnemo.updated_at".into(), json!((hlc / 1000) as i64));
                m.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                let vh = memory_version_hash_for_write(m);
                m.metadata.insert("_mnemo.ver".into(), json!(vh));
            }
        }
        SynOp::AddFact { val, unstamped } => {
            let id = ulid(hlc, unique_rand);
            let mut m = Memory::new(
                format!("new-fact-{val}-r{replica_id}"),
                MemoryType::Semantic,
                vec4(val as u32 + 100),
            )
            .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (hlc / 1000) as i64;
            m.accessed_at = m.created_at;
            if !unstamped {
                stamp_new_memory(&mut m, hlc);
            }
            rep.records.insert(id, m);
        }
        SynOp::WriteKeyed {
            slot,
            val,
            settle,
            older_mark,
        } => {
            let key_name = format!("k{}", slot % 2);
            let prev_head = rep
                .records
                .values()
                .filter(|m| {
                    m.metadata.get("_mnemo.key").and_then(Value::as_str) == Some(key_name.as_str())
                        && !m.metadata.contains_key("_mnemo.superseded_by")
                })
                .map(|m| m.id)
                .max();
            let new_id = ulid(hlc, unique_rand);
            let mut rec = Memory::new(
                format!("keyed-{key_name}-v{val}-r{replica_id}"),
                MemoryType::Semantic,
                vec4(val as u32 + 200),
            )
            .with_scope(Scope::Shared);
            rec.id = new_id;
            rec.created_at = (hlc / 1000) as i64;
            rec.accessed_at = rec.created_at;
            rec.metadata.insert("_mnemo.key".into(), json!(key_name));
            if let Some(prev) = prev_head {
                rec.metadata
                    .insert("_mnemo.supersedes".into(), json!(prev.to_string()));
            }
            stamp_new_memory(&mut rec, hlc);

            if let Some(old_id) = prev_head {
                if let Some(old) = rep.records.get_mut(&old_id) {
                    if older_mark {
                        // Pre-v0.21 in-place mark leaving old `_mnemo.ver` intact.
                        old.metadata
                            .insert("_mnemo.superseded_by".into(), json!(new_id.to_string()));
                        old.metadata
                            .insert("_mnemo.invalid_at".into(), json!(rec.created_at));
                    } else {
                        record_own_prev(old);
                        old.metadata
                            .insert("_mnemo.superseded_by".into(), json!(new_id.to_string()));
                        old.metadata
                            .insert("_mnemo.invalid_at".into(), json!(rec.created_at));
                        old.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                        let vh = memory_version_hash_for_write(old);
                        old.metadata.insert("_mnemo.ver".into(), json!(vh));
                    }
                }
            }
            if settle {
                let conflict_ids: Vec<Ulid> = rep
                    .records
                    .values()
                    .filter(|m| {
                        m.metadata.get("_mnemo.key").and_then(Value::as_str)
                            == Some(key_name.as_str())
                            && m.metadata
                                .get("_mnemo.merge_conflict")
                                .and_then(Value::as_bool)
                                == Some(true)
                    })
                    .map(|m| m.id)
                    .collect();
                for cid in conflict_ids {
                    if let Some(old) = rep.records.get_mut(&cid) {
                        record_own_prev(old);
                        old.metadata.remove("_mnemo.merge_conflict");
                        old.metadata
                            .insert("_mnemo.merge_settled".into(), json!(true));
                        old.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                        let vh = memory_version_hash_for_write(old);
                        old.metadata.insert("_mnemo.ver".into(), json!(vh));
                    }
                }
            }
            rep.records.insert(new_id, rec);
        }
        SynOp::DeleteFact { target, markerless } => {
            let id = ulid(BASE_MS, 1 + (target as u128 % 3));
            let removed = rep.records.remove(&id);
            if markerless {
                rep.deleted.insert(id);
            } else if removed.is_some() {
                let tid = ulid(hlc, unique_rand);
                let mut t = Memory::new("", MemoryType::Working, vec4(0)).with_scope(Scope::Shared);
                t.id = tid;
                t.created_at = (hlc / 1000) as i64;
                t.accessed_at = t.created_at;
                t.metadata.insert("_mnemo.kind".into(), json!("tombstone"));
                t.metadata
                    .insert("_mnemo.tombstone_of".into(), json!(id.to_string()));
                stamp_new_memory(&mut t, hlc);
                rep.records.insert(tid, t);
            }
        }
        SynOp::DeleteKeyedHead { slot } => {
            let key_name = format!("k{}", slot % 2);
            let head = rep
                .records
                .values()
                .filter(|m| {
                    m.metadata.get("_mnemo.key").and_then(Value::as_str) == Some(key_name.as_str())
                })
                .map(|m| m.id)
                .max();
            if let Some(hid) = head {
                if let Some(old) = rep.records.remove(&hid) {
                    let tid = ulid(hlc, unique_rand);
                    let mut t =
                        Memory::new("", MemoryType::Working, vec4(0)).with_scope(Scope::Shared);
                    t.id = tid;
                    t.created_at = (hlc / 1000) as i64;
                    t.accessed_at = t.created_at;
                    t.metadata.insert("_mnemo.kind".into(), json!("tombstone"));
                    t.metadata
                        .insert("_mnemo.tombstone_of".into(), json!(hid.to_string()));
                    t.metadata
                        .insert("_mnemo.tombstone_key".into(), json!(key_name));
                    let ts = match old.metadata.get("_mnemo.merge_linked") {
                        None => old
                            .metadata
                            .get("_mnemo.supersedes")
                            .cloned()
                            .unwrap_or(Value::Null),
                        Some(v) => v.clone(),
                    };
                    t.metadata.insert("_mnemo.tombstone_supersedes".into(), ts);
                    if old.metadata.contains_key("_mnemo.merge_linked") {
                        if let Some(sup) = old.metadata.get("_mnemo.supersedes").cloned() {
                            t.metadata.insert("_mnemo.tombstone_after".into(), sup);
                        }
                    }
                    stamp_new_memory(&mut t, hlc);
                    rep.records.insert(tid, t);
                }
            }
        }
        SynOp::EditEssence { val, resolve } => {
            let id = ulid(BASE_MS, 20);
            if let Some(m) = rep.records.get_mut(&id) {
                record_own_prev(m);
                m.content = format!("essence-v{val}-r{replica_id}");
                if resolve {
                    m.metadata.insert("_mnemo.status".into(), json!("resolved"));
                    let mut hist = m
                        .metadata
                        .get("_mnemo.status_history")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    hist.push(json!({
                        "at": (hlc / 1000) as i64,
                        "from": "open",
                        "to": "resolved",
                        "by": format!("agent-{replica_id}"),
                    }));
                    m.metadata
                        .insert("_mnemo.status_history".into(), Value::Array(hist));
                }
                m.metadata.remove("_mnemo.merge_heads");
                m.metadata.remove("_mnemo.merge_conflict");
                m.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                let vh = memory_version_hash_for_write(m);
                m.metadata.insert("_mnemo.ver".into(), json!(vh));
            }
        }
        SynOp::TaskStep { to_status, agent } => {
            let id = ulid(BASE_MS, 30);
            if let Some(m) = rep.records.get_mut(&id) {
                let cur_st = m
                    .metadata
                    .get("_mnemo.status")
                    .and_then(Value::as_str)
                    .unwrap_or("queued")
                    .to_string();
                if cur_st == "done" {
                    return;
                }
                let next_st = match to_status % 4 {
                    0 => "active",
                    1 => "ready",
                    2 => "blocked",
                    _ => "done",
                };
                record_own_prev(m);
                m.metadata.insert("_mnemo.status".into(), json!(next_st));
                if next_st == "active" {
                    m.metadata
                        .insert("_mnemo.owner".into(), json!(format!("agent-{agent}")));
                }
                let mut hist = m
                    .metadata
                    .get("_mnemo.status_history")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                hist.push(json!({
                    "at": (hlc / 1000) as i64,
                    "from": cur_st,
                    "to": next_st,
                    "by": format!("agent-{agent}"),
                }));
                m.metadata
                    .insert("_mnemo.status_history".into(), Value::Array(hist));
                m.metadata.remove("_mnemo.merge_heads");
                m.metadata.remove("_mnemo.merge_conflict");
                m.metadata.remove("_mnemo.merge_status_conflict");
                m.metadata.remove("_mnemo.merge_status_heads");
                m.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                let vh = memory_version_hash_for_write(m);
                m.metadata.insert("_mnemo.ver".into(), json!(vh));
            }
        }
        SynOp::FindingVerify { val } => {
            let id = ulid(BASE_MS, 40);
            if let Some(m) = rep.records.get_mut(&id) {
                record_own_prev(m);
                m.content = format!("finding-v{val}-r{replica_id}");
                m.metadata.insert("_mnemo.status".into(), json!("verified"));
                m.metadata.insert("_mnemo.visibility".into(), json!("team"));
                let mut hist = m
                    .metadata
                    .get("_mnemo.status_history")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                hist.push(json!({
                    "at": (hlc / 1000) as i64,
                    "from": "open",
                    "to": "verified",
                    "by": format!("reviewer-{replica_id}"),
                }));
                m.metadata
                    .insert("_mnemo.status_history".into(), Value::Array(hist));
                m.metadata.remove("_mnemo.merge_heads");
                m.metadata.remove("_mnemo.merge_conflict");
                m.metadata.remove("_mnemo.merge_status_conflict");
                m.metadata.remove("_mnemo.merge_status_heads");
                m.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                let vh = memory_version_hash_for_write(m);
                m.metadata.insert("_mnemo.ver".into(), json!(vh));
            }
        }
        SynOp::AddSameNameTask { slug, val } => {
            let id = ulid(hlc, unique_rand);
            let mut m = Memory::new(
                format!("task-body-{val}-r{replica_id}"),
                MemoryType::Semantic,
                vec4(300 + val as u32),
            )
            .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (hlc / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("task"));
            m.metadata
                .insert("_mnemo.slug".into(), json!(format!("dup-{}", slug % 2)));
            m.metadata.insert("_mnemo.status".into(), json!("queued"));
            stamp_new_memory(&mut m, hlc);
            rep.records.insert(id, m);
        }
        SynOp::MsgProgress { agent, ack } => {
            let id = ulid(BASE_MS, 50);
            if let Some(m) = rep.records.get_mut(&id) {
                record_own_prev(m);
                let ag = format!("agent-{agent}");
                let mut seen: BTreeSet<String> = m
                    .metadata
                    .get("_mnemo.seen_by")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                seen.insert(ag);
                m.metadata.insert(
                    "_mnemo.seen_by".into(),
                    Value::Array(seen.into_iter().map(Value::String).collect()),
                );
                if m.metadata.get("_mnemo.delivery").and_then(Value::as_str) != Some("done") {
                    m.metadata.insert("_mnemo.delivery".into(), json!("seen"));
                }
                if ack {
                    m.metadata.insert("_mnemo.status".into(), json!("acked"));
                    m.metadata
                        .insert("_mnemo.acked_at".into(), json!((hlc / 1000) as i64));
                    m.metadata.insert("_mnemo.delivery".into(), json!("done"));
                }
                m.metadata.remove("_mnemo.merge_heads");
                m.metadata.remove("_mnemo.merge_conflict");
                m.metadata.insert("_mnemo.hlc".into(), json!(hlc));
                let vh = memory_version_hash_for_write(m);
                m.metadata.insert("_mnemo.ver".into(), json!(vh));
            }
        }
        SynOp::WriteTurnPart { turn, part, val } => {
            let id = ulid(hlc, unique_rand);
            let mut m = Memory::new(
                format!("turn-{turn}-p{part}-v{val}"),
                MemoryType::Episodic,
                vec4(400 + val as u32),
            )
            .with_scope(Scope::Shared);
            m.id = id;
            m.created_at = (hlc / 1000) as i64;
            m.accessed_at = m.created_at;
            m.metadata.insert("_mnemo.kind".into(), json!("turn"));
            m.metadata.insert("_mnemo.thread".into(), json!("thr-0"));
            m.metadata
                .insert("_mnemo.turn_id".into(), json!(format!("turn-{}", turn % 2)));
            m.metadata.insert("_mnemo.part".into(), json!(part as u64));
            stamp_new_memory(&mut m, hlc);
            rep.records.insert(id, m);
        }
        SynOp::DeleteTurn { turn } => {
            let turn_id = format!("turn-{}", turn % 2);
            let matching: Vec<Ulid> = rep
                .records
                .values()
                .filter(|m| {
                    m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("turn")
                        && m.metadata.get("_mnemo.thread").and_then(Value::as_str) == Some("thr-0")
                        && m.metadata.get("_mnemo.turn_id").and_then(Value::as_str)
                            == Some(turn_id.as_str())
                })
                .map(|m| m.id)
                .collect();
            for (idx, tid_target) in matching.into_iter().enumerate() {
                rep.records.remove(&tid_target);
                let tid = ulid(hlc, unique_rand + idx as u128 + 1);
                let mut t = Memory::new("", MemoryType::Working, vec4(0)).with_scope(Scope::Shared);
                t.id = tid;
                t.created_at = (hlc / 1000) as i64;
                t.accessed_at = t.created_at;
                t.metadata.insert("_mnemo.kind".into(), json!("tombstone"));
                t.metadata
                    .insert("_mnemo.tombstone_of".into(), json!(tid_target.to_string()));
                t.metadata
                    .insert("_mnemo.tombstone_thread".into(), json!("thr-0"));
                t.metadata
                    .insert("_mnemo.tombstone_turn".into(), json!(turn_id));
                stamp_new_memory(&mut t, hlc);
                rep.records.insert(tid, t);
            }
        }
    }
}

fn canonical_memories(recs: &[Memory]) -> Vec<Value> {
    let mut sorted: Vec<&Memory> = recs
        .iter()
        .filter(|m| {
            !matches!(
                m.metadata.get("_mnemo.kind").and_then(Value::as_str),
                Some("claim" | "presence")
            )
        })
        .collect();
    sorted.sort_by_key(|m| m.id);
    sorted
        .into_iter()
        .map(|m| serde_json::to_value(m).expect("serialize memory"))
        .collect()
}

fn diff_values(left: &[Value], right: &[Value]) -> String {
    let key = |v: &Value| v["id"].as_str().unwrap_or("").to_string();
    let lm: BTreeMap<String, &Value> = left.iter().map(|v| (key(v), v)).collect();
    let rm: BTreeMap<String, &Value> = right.iter().map(|v| (key(v), v)).collect();
    let mut out = String::new();
    for k in lm.keys().chain(rm.keys()).collect::<BTreeSet<_>>() {
        if lm.get(k) != rm.get(k) {
            let fmt = |v: Option<&&Value>| {
                v.map_or_else(
                    || "absent".to_string(),
                    |val| {
                        let mut c = (*val).clone();
                        if let Some(obj) = c.as_object_mut() {
                            obj.remove("vector");
                        }
                        c.to_string()
                    },
                )
            };
            out.push_str(&format!(
                "\n{k}\n  sync::core: {}\n  merge_core: {}",
                fmt(lm.get(k)),
                fmt(rm.get(k))
            ));
        }
    }
    out
}

fn merge_live(a: &MemReplica, b: &MemReplica) -> Vec<Memory> {
    let (ar, ad) = a.as_vecs();
    let (br, bd) = b.as_vecs();
    Mnemo::__merge_records_for_testing(ar, ad, br, bd, NOW_MS).0
}

fn hasher_for(a: &MemReplica, b: &MemReplica) -> ProdHasher {
    let all: Vec<Memory> = a
        .records
        .values()
        .chain(b.records.values())
        .cloned()
        .collect();
    ProdHasher::from_memories(&all)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    /// **Oracle cross-check (2,048 cases):**
    /// `sync::core::merge_states` (with `ProdHasher` + `Memory` projection)
    /// produces the EXACT same output records, metadata, conflict copies,
    /// tombstones, relinked chains, and versions as live `store::merge::merge_core`
    /// (`Mnemo::__merge_records_for_testing`) on randomized multi-kind states.
    #[test]
    fn oracle_sync_core_matches_live_merge_core_2048(
        ops_a in prop::collection::vec(syn_op_strategy(), 1..8),
        ops_b in prop::collection::vec(syn_op_strategy(), 1..8),
        clock_a in prop_oneof![Just(0i64), Just(5000), Just(-5000)],
        clock_b in prop_oneof![Just(0i64), Just(5000), Just(-5000)],
    ) {
        let mut a = MemReplica::base();
        let mut b = MemReplica::base();
        for (i, op) in ops_a.iter().enumerate() {
            apply_syn_op(&mut a, op, 1, i as u64 + 1, clock_a);
        }
        for (i, op) in ops_b.iter().enumerate() {
            apply_syn_op(&mut b, op, 2, i as u64 + 1, clock_b);
        }

        let live = merge_live(&a, &b);
        let h = hasher_for(&a, &b);
        let pure_state = merge_states(&a.to_core(), &b.to_core(), NOW_MS, &h);
        let pure = memories_from_state(&pure_state);

        let left = canonical_memories(&pure);
        let right = canonical_memories(&live);
        prop_assert!(
            left == right,
            "sync::core diverged from live merge::merge_core:{}",
            diff_values(&left, &right)
        );
    }

    /// **All 6 sync/merge laws on larger production inputs (2,048 cases):**
    ///
    /// - Law 1: Commutativity across concurrent causal streams (`A1 -> A2`
    ///   interleaved with `B` and `C`).
    /// - Law 2: Associativity (`merge(merge(A, B), C) == merge(A, merge(B, C))`).
    /// - Law 3: Idempotence (`apply(apply(S, E), E) == apply(S, E)` on raw
    ///   older-build states and `merge(norm(X), norm(X)) == norm(X)`).
    /// - Law 6: Single-envelope `apply(A, export(B, S0)) == merge_core(A, B)`
    ///   AND 2-envelope split `apply(apply(A, E1), E2) == apply(apply(A, E2), E1) == merge_core(A, B)`.
    #[test]
    fn all_six_laws_on_larger_inputs_2048(
        ops_a1 in prop::collection::vec(syn_op_strategy(), 1..4),
        ops_a2 in prop::collection::vec(syn_op_strategy(), 1..4),
        ops_b in prop::collection::vec(syn_op_strategy(), 1..5),
        ops_c in prop::collection::vec(syn_op_strategy(), 1..4),
        split_seed in any::<u64>(),
    ) {
        let base_rep = MemReplica::base();
        let s0 = base_rep.to_core();

        let mut a1_rep = base_rep.clone();
        for (i, op) in ops_a1.iter().enumerate() {
            apply_syn_op(&mut a1_rep, op, 1, i as u64 + 1, 0);
        }
        let mut a2_rep = a1_rep.clone();
        for (i, op) in ops_a2.iter().enumerate() {
            apply_syn_op(&mut a2_rep, op, 1, (ops_a1.len() + i) as u64 + 1, 0);
        }
        let mut b_rep = base_rep.clone();
        for (i, op) in ops_b.iter().enumerate() {
            apply_syn_op(&mut b_rep, op, 2, i as u64 + 1, 200);
        }
        let mut c_rep = base_rep.clone();
        for (i, op) in ops_c.iter().enumerate() {
            apply_syn_op(&mut c_rep, op, 3, i as u64 + 1, -200);
        }

        let h = ProdHasher { dims: 4 };
        let a1 = a1_rep.to_core();
        let a2 = a2_rep.to_core();
        let b = b_rep.to_core();
        let c = c_rep.to_core();

        // Envelopes for Law 1 & Law 6.
        let e_a1 = export_envelope(&a1, &s0, &h);
        let e_a2 = export_envelope(&a2, &a1, &h);
        let e_b = export_envelope(&b, &s0, &h);
        let e_c = export_envelope(&c, &s0, &h);

        // Law 1: Commutativity across concurrent causal replica streams.
        let i1 = apply_envelope(
            &apply_envelope(
                &apply_envelope(&apply_envelope(&s0, &e_a1, NOW_MS, &h), &e_a2, NOW_MS, &h),
                &e_b,
                NOW_MS,
                &h,
            ),
            &e_c,
            NOW_MS,
            &h,
        );
        let i2 = apply_envelope(
            &apply_envelope(
                &apply_envelope(&apply_envelope(&s0, &e_b, NOW_MS, &h), &e_a1, NOW_MS, &h),
                &e_c,
                NOW_MS,
                &h,
            ),
            &e_a2,
            NOW_MS,
            &h,
        );
        let i3 = apply_envelope(
            &apply_envelope(
                &apply_envelope(&apply_envelope(&s0, &e_c, NOW_MS, &h), &e_b, NOW_MS, &h),
                &e_a1,
                NOW_MS,
                &h,
            ),
            &e_a2,
            NOW_MS,
            &h,
        );
        prop_assert_eq!(
            canonical_memories(&memories_from_state(&i1)),
            canonical_memories(&memories_from_state(&i2))
        );
        prop_assert_eq!(
            canonical_memories(&memories_from_state(&i1)),
            canonical_memories(&memories_from_state(&i3))
        );

        // Law 2: Associativity.
        let ab_c = merge_states(&merge_states(&a2, &b, NOW_MS, &h), &c, NOW_MS, &h);
        let a_bc = merge_states(&a2, &merge_states(&b, &c, NOW_MS, &h), NOW_MS, &h);
        prop_assert_eq!(
            canonical_memories(&memories_from_state(&ab_c)),
            canonical_memories(&memories_from_state(&a_bc))
        );

        // Law 3: Idempotence (apply(apply(S, E), E) == apply(S, E) AND merge(norm(X), norm(X)) == norm(X)).
        let once = apply_envelope(&a2, &e_b, NOW_MS, &h);
        let twice = apply_envelope(&once, &e_b, NOW_MS, &h);
        prop_assert_eq!(
            canonical_memories(&memories_from_state(&once)),
            canonical_memories(&memories_from_state(&twice))
        );
        let norm_a = normalize(&a2, NOW_MS, &h);
        let norm_aa = merge_states(&norm_a, &norm_a, NOW_MS, &h);
        prop_assert_eq!(
            canonical_memories(&memories_from_state(&norm_a)),
            canonical_memories(&memories_from_state(&norm_aa))
        );

        // Law 6: Oracle equivalence against live `merge_core` on BOTH single-envelope
        // AND 2-envelope split exports.
        let live_oracle = canonical_memories(&merge_live(&a2_rep, &b_rep));
        let applied_single = canonical_memories(&memories_from_state(&once));
        prop_assert!(
            applied_single == live_oracle,
            "Law 6 single-envelope mismatch:{}",
            diff_values(&applied_single, &live_oracle)
        );

        let (e1, e2) = split_envelopes(&e_b, |rec| {
            let mut hasher = Sha256::new();
            hasher.update(split_seed.to_le_bytes());
            hasher.update(rec.id.to_be_bytes());
            hasher.finalize()[0] & 1 == 1
        });
        let s_12 = apply_envelope(&apply_envelope(&a2, &e1, NOW_MS, &h), &e2, NOW_MS, &h);
        let s_21 = apply_envelope(&apply_envelope(&a2, &e2, NOW_MS, &h), &e1, NOW_MS, &h);
        let c_12 = canonical_memories(&memories_from_state(&s_12));
        let c_21 = canonical_memories(&memories_from_state(&s_21));
        prop_assert!(
            c_12 == live_oracle,
            "Law 6 split-envelope (1,2) mismatch:{}",
            diff_values(&c_12, &live_oracle)
        );
        prop_assert!(
            c_21 == live_oracle,
            "Law 6 split-envelope (2,1) mismatch:{}",
            diff_values(&c_21, &live_oracle)
        );
    }
}

// Law 4 & Law 5 dedicated production-hasher property tests (2,048 cases):
// delete permanence (`saved_again`, `RB-020.3` `kept_copies`, markerless deletes)
// and settled-conflict permanence (fact, keyed slot, essence).
proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn laws_4_and_5_permanence_2048(
        val_a in 0u8..8,
        val_b in 0u8..8,
        val_settle in 0u8..8,
        markerless in any::<bool>(),
    ) {
        prop_assume!(val_a != val_b);
        let h = ProdHasher { dims: 4 };
        let base_rep = MemReplica::base();

        // Law 4a: standard or markerless delete beats concurrent edit & never resurrects.
        {
            let mut a = base_rep.clone();
            let mut b = base_rep.clone();
            apply_syn_op(&mut a, &SynOp::DeleteFact { target: 0, markerless }, 1, 1, 0);
            apply_syn_op(&mut b, &SynOp::EditFact { target: 0, val: val_b }, 2, 1, 500);
            let target = ulid(BASE_MS, 1).0;
            let ab = merge_states(&a.to_core(), &b.to_core(), NOW_MS, &h);
            let ab_b = merge_states(&ab, &b.to_core(), NOW_MS, &h);
            prop_assert!(!ab.records.contains_key(&target));
            prop_assert!(!ab_b.records.contains_key(&target));
        }

        // Law 4b (`saved_again`): re-saved turn beside its tombstone survives while peer's pre-delete turn is dropped.
        {
            let mut a = MemReplica { records: BTreeMap::new(), deleted: BTreeSet::new() };
            apply_syn_op(&mut a, &SynOp::WriteTurnPart { turn: 0, part: 0, val: 0 }, 1, 1, 0);
            apply_syn_op(&mut a, &SynOp::DeleteTurn { turn: 0 }, 1, 2, 0);
            apply_syn_op(&mut a, &SynOp::WriteTurnPart { turn: 0, part: 0, val: val_a }, 1, 3, 0);
            let resaved_id = a.records.values()
                .find(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("turn"))
                .expect("resaved turn")
                .id;

            let mut b = MemReplica { records: BTreeMap::new(), deleted: BTreeSet::new() };
            apply_syn_op(&mut b, &SynOp::WriteTurnPart { turn: 0, part: 0, val: val_b }, 2, 1, -50);
            let peer_id = b.records.keys().next().copied().expect("peer turn");

            let ab = merge_states(&a.to_core(), &b.to_core(), NOW_MS, &h);
            prop_assert!(ab.records.contains_key(&resaved_id.0));
            prop_assert!(!ab.records.contains_key(&peer_id.0));
            prop_assert_eq!(
                canonical_memories(&memories_from_state(&ab)),
                canonical_memories(&merge_live(&a, &b))
            );
        }

        // Law 4c (`RB-020.3` `kept_copies`) + Law 5a (fact conflict settlement):
        {
            let mut a = base_rep.clone();
            let mut b = base_rep.clone();
            apply_syn_op(&mut a, &SynOp::EditFact { target: 0, val: val_a }, 1, 1, 0);
            apply_syn_op(&mut b, &SynOp::EditFact { target: 0, val: val_b }, 2, 1, 100);
            let src = ulid(BASE_MS, 1).0;
            let m = merge_states(&a.to_core(), &b.to_core(), NOW_MS, &h);
            let cp_id = m
                .records
                .values()
                .find(|r| pristine_copy(r, &h) && r.merge_source == Some(src))
                .expect("conflict copy")
                .id;

            // Keep copy beside source tombstone -> copy survives, source stays deleted.
            let mut x_rep = MemReplica {
                records: memories_from_state(&m).into_iter().map(|r| (r.id, r)).collect(),
                deleted: BTreeSet::new(),
            };
            apply_syn_op(&mut x_rep, &SynOp::DeleteFact { target: 0, markerless: false }, 3, 5, 200);
            let xm = merge_states(&x_rep.to_core(), &m, NOW_MS, &h);
            prop_assert!(!xm.records.contains_key(&src));
            prop_assert!(xm.records.contains_key(&cp_id));

            // Settle conflict on source -> conflict copy & flag never return on re-merge.
            let mut settled_rep = MemReplica {
                records: memories_from_state(&m).into_iter().map(|r| (r.id, r)).collect(),
                deleted: BTreeSet::new(),
            };
            apply_syn_op(&mut settled_rep, &SynOp::EditFact { target: 0, val: val_settle }, 4, 6, 300);
            let settled = settled_rep.to_core();
            for pre in [&a.to_core(), &b.to_core(), &m] {
                let out = merge_states(&settled, pre, NOW_MS, &h);
                prop_assert!(!out.records.contains_key(&cp_id));
                prop_assert!(!out.records[&src].merge_conflict);
            }
        }
    }
}

/// Real on-disk `Mnemo` engine cross-check: exercises actual `Mnemo` API writes
/// (facts, keyed facts, tasks, essence, turns, messages, older-build writes,
/// and deletes) and verifies `sync::core` (`ProdHasher`) matches live
/// `Mnemo::__merge_records_for_testing` record-for-record.
#[test]
fn real_mnemo_api_records_match_live_merge_core() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let p_base = dir.path().join("base.mnemo");
    let shared_fact_id = {
        let mut db = Mnemo::create(&p_base, PW, cfg).unwrap();
        db.remember(Memory::scaffold_manifest(4)).unwrap();
        let fid = db
            .remember(Memory::new("shared fact", MemoryType::Semantic, vec4(1)))
            .unwrap();
        db.remember_keyed(
            Memory::new("initial", MemoryType::Semantic, vec4(2)),
            "config.mode",
        )
        .unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "phase-0",
            None,
        )
        .unwrap();
        let mut spec = TaskSpec::new("Step 1");
        spec.role = Some("worker".into());
        db.task_add(&spec).unwrap();
        db.close().unwrap();
        fid
    };

    let p_a = dir.path().join("a.mnemo");
    let p_b = dir.path().join("b.mnemo");
    std::fs::copy(&p_base, &p_a).unwrap();
    std::fs::copy(&p_base, &p_b).unwrap();

    // Diverge A (including older-build write + disjoint turn part 0).
    let (mut a_recs, a_dels) = {
        let mut db = Mnemo::open(&p_a, PW).unwrap();
        let patch = MemoryPatch {
            content: Some("shared fact from A".into()),
            vector: Some(vec4(11)),
            ..Default::default()
        };
        db.update(&shared_fact_id, patch).unwrap();
        db.remember_keyed(
            Memory::new("mode-A", MemoryType::Semantic, vec4(3)),
            "config.mode",
        )
        .unwrap();
        db.__write_as_older_build_for_testing(true);
        db.remember(Memory::new("older-A", MemoryType::Semantic, vec4(5)))
            .unwrap();
        db.__write_as_older_build_for_testing(false);
        db.close().unwrap();
        let mut ro = Mnemo::open_read_only(&p_a, PW).unwrap();
        ro.__merge_input_for_testing().unwrap()
    };
    let mut t0 = Memory::new("part 0 text", MemoryType::Episodic, vec4(4));
    t0.metadata.insert("_mnemo.kind".into(), json!("turn"));
    t0.metadata.insert("_mnemo.thread".into(), json!("thr-1"));
    t0.metadata.insert("_mnemo.turn_id".into(), json!("t-1"));
    t0.metadata.insert("_mnemo.part".into(), json!(0));
    a_recs.push(t0);

    // Diverge B (concurrent edits + disjoint turn part 1 + message).
    let (mut b_recs, b_dels) = {
        let mut db = Mnemo::open(&p_b, PW).unwrap();
        let patch = MemoryPatch {
            content: Some("shared fact from B".into()),
            vector: Some(vec4(12)),
            ..Default::default()
        };
        db.update(&shared_fact_id, patch).unwrap();
        db.remember_keyed(
            Memory::new("mode-B", MemoryType::Semantic, vec4(6)),
            "config.mode",
        )
        .unwrap();
        db.post(
            "planner-a",
            "DONE: step-1",
            "",
            &[],
            None,
            Some("worker-a"),
            None,
        )
        .unwrap();
        db.close().unwrap();
        let mut ro = Mnemo::open_read_only(&p_b, PW).unwrap();
        ro.__merge_input_for_testing().unwrap()
    };
    let mut t1 = Memory::new("part 1 text", MemoryType::Episodic, vec4(7));
    t1.metadata.insert("_mnemo.kind".into(), json!("turn"));
    t1.metadata.insert("_mnemo.thread".into(), json!("thr-1"));
    t1.metadata.insert("_mnemo.turn_id".into(), json!("t-1"));
    t1.metadata.insert("_mnemo.part".into(), json!(1));
    b_recs.push(t1);

    let now = NOW_MS;
    let (live_ab, _) = Mnemo::__merge_records_for_testing(
        a_recs.clone(),
        a_dels.clone(),
        b_recs.clone(),
        b_dels.clone(),
        now,
    );
    let all: Vec<Memory> = a_recs.iter().chain(b_recs.iter()).cloned().collect();
    let h = ProdHasher::from_memories(&all);
    let sa = state_from_memories(&a_recs, &a_dels);
    let sb = state_from_memories(&b_recs, &b_dels);
    let pure_ab = memories_from_state(&merge_states(&sa, &sb, now, &h));

    let left = canonical_memories(&pure_ab);
    let right = canonical_memories(&live_ab);
    assert!(
        left == right,
        "real Mnemo API records diverged between sync::core and merge::merge_core:{}",
        diff_values(&left, &right)
    );
    // Verify both disjoint turn parts (part 0 and part 1) survived!
    assert!(pure_ab.iter().any(|m| {
        m.metadata.get("_mnemo.thread").and_then(Value::as_str) == Some("thr-1")
            && m.metadata.get("_mnemo.part").and_then(Value::as_u64) == Some(0)
    }));
    assert!(pure_ab.iter().any(|m| {
        m.metadata.get("_mnemo.thread").and_then(Value::as_str) == Some("thr-1")
            && m.metadata.get("_mnemo.part").and_then(Value::as_u64) == Some(1)
    }));
}
