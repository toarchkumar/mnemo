//! v0.22.0 step 3 (`decision.merge-no-rush`, `RB-021.3..5`, `RB-021.7`,
//! `REV-024.1..3`): property tests for encrypted incremental sync.
//!
//! Covers:
//! 1. 2,048-case real `MNSYNC1` envelope pipeline (AES-256-GCM + zstd +
//!    power-of-two padding + visibility split + chunking + shuffled /
//!    out-of-order / duplicate delivery across 3 replicas vs `sync::core`).
//! 2. On-disk two-replica `sync_folder` equivalence with whole-brain
//!    `Mnemo::merge_files` (facts across `public`/`team`/`private`, keyed
//!    slots, edits, deletes, essence, tasks, turns, thread forget, pre-v0.21
//!    unstamped writes and markerless deletes, clock skew, chunking, zero
//!    import->export ping-pong, and local PITR snapshot survival).
//! 3. On-disk three-replica out-of-order single-file delivery, duplicate
//!    replay, sequence-gap isolation, chunked export, multi-round convergence,
//!    zero ping-pong, and local PITR snapshot survival.
//!
//! Run `PROPTEST_CASES=2048 cargo test --manifest-path mnemo/Cargo.toml --locked --test proptest_sync`
//! for the full 2,048-case stress run on all properties.

use std::collections::BTreeMap;
use std::path::Path;

use mnemo_engine::sync::core::merge_states;
use mnemo_engine::sync::envelope::{
    open_envelope_bytes, seal_envelope, EnvelopeHeader, EnvelopePayload, EnvelopeRecord,
    ENVELOPE_FLAGS_V1, ENVELOPE_VERSION,
};
use mnemo_engine::sync::{memories_from_state, state_from_memories, ProdHasher};
use mnemo_engine::{
    EssenceScope, EssenceSection, KdfParams, KeyScope, Memory, MemoryPatch, MemoryType,
    MergeOptions, MergeSecret, Mnemo, MnemoConfig, SyncCloneOptions, SyncExportOptions,
    SyncFolderOptions, SyncImportOptions, SyncInitOptions, TaskSpec, ThreadTurn, Ulid,
    MNEMO_META_INVALID_AT, MNEMO_META_VISIBILITY,
};
use proptest::prelude::*;
use serde_json::Value;

const RAW_KEY: [u8; 32] = [0x5Au8; 32];
const HOUR: i64 = 3_600_000;

fn env_cases(default_cases: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default_cases)
}

#[derive(Clone, Debug)]
enum Op {
    Remember(u8, u8),
    Keyed(u8, u8),
    Edit(u8, u8),
    Forget(u8),
    ForgetKeyed(u8),
    EssenceEdit(u8),
    EssenceResolve,
    TaskAdd(u8),
    TaskTake,
    TaskReady,
    TaskBlock,
    TaskNote(u8),
    Turn(u8),
    ThreadForget,
    OlderRemember(u8),
    OlderKeyed(u8, u8),
    OlderForget(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<u8>(), 0u8..3).prop_map(|(x, v)| Op::Remember(x, v)),
        (0u8..3, any::<u8>()).prop_map(|(k, v)| Op::Keyed(k, v)),
        (any::<u8>(), 0u8..4).prop_map(|(t, v)| Op::Edit(t, v)),
        any::<u8>().prop_map(Op::Forget),
        (0u8..3).prop_map(Op::ForgetKeyed),
        (0u8..4).prop_map(Op::EssenceEdit),
        Just(Op::EssenceResolve),
        (0u8..3).prop_map(Op::TaskAdd),
        Just(Op::TaskTake),
        Just(Op::TaskReady),
        Just(Op::TaskBlock),
        (0u8..4).prop_map(Op::TaskNote),
        (0u8..4).prop_map(Op::Turn),
        Just(Op::ThreadForget),
        any::<u8>().prop_map(Op::OlderRemember),
        (0u8..3, any::<u8>()).prop_map(|(k, v)| Op::OlderKeyed(k, v)),
        any::<u8>().prop_map(Op::OlderForget),
    ]
}

fn clock_offset() -> impl Strategy<Value = i64> {
    prop_oneof![Just(0i64), Just(HOUR), Just(-HOUR), Just(1i64)]
}

fn chunk_opt() -> impl Strategy<Value = Option<usize>> {
    prop_oneof![Just(None), Just(Some(4096usize))]
}

fn vector(n: u32) -> Vec<f32> {
    let x = n as f32;
    vec![1.0 + (x * 0.37).sin(), (x * 0.11).cos(), 0.5, 0.25]
}

fn cfg() -> MnemoConfig {
    MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn vis_str(code: u8) -> &'static str {
    match code % 3 {
        0 => "public",
        1 => "team",
        _ => "private",
    }
}

fn facts(db: &mut Mnemo) -> Vec<Ulid> {
    let mut ids: Vec<Ulid> = db
        .memories()
        .unwrap()
        .into_iter()
        .filter(|m| {
            m.metadata.get("_mnemo.kind").is_none()
                && m.metadata.get("topic").and_then(Value::as_str) != Some("manifest")
                && m.metadata.get("_mnemo.key").is_none()
        })
        .map(|m| m.id)
        .collect();
    ids.sort();
    ids
}

fn of_kind(db: &mut Mnemo, kind: &str) -> Vec<Memory> {
    let mut ms: Vec<Memory> = db
        .memories()
        .unwrap()
        .into_iter()
        .filter(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some(kind))
        .collect();
    ms.sort_by_key(|m| m.id);
    ms
}

/// Seed a sync-initialized base brain and return its pre-sync snapshot `txn_id`.
fn seed_base(path: &Path) -> u64 {
    let mut db = Mnemo::create_with_key(path, &RAW_KEY, cfg()).unwrap();
    db.remember(Memory::scaffold_manifest(4)).unwrap();
    for i in 0..3u32 {
        let mut m = Memory::new(format!("base fact {i}"), MemoryType::Semantic, vector(i));
        m.metadata.insert(
            MNEMO_META_VISIBILITY.into(),
            Value::String(vis_str(i as u8).into()),
        );
        db.remember(m).unwrap();
    }
    db.remember_keyed(
        Memory::new("key zero base", MemoryType::Semantic, vector(10)),
        "k0",
    )
    .unwrap();
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Open,
        "an open item",
        None,
    )
    .unwrap();
    db.set_author(Some("planner-a".into()));
    let mut spec = TaskSpec::new("The base task");
    spec.role = Some("worker".into());
    db.task_add(&spec).unwrap();
    db.flush().unwrap();
    db.sync_init(&SyncInitOptions {
        device_label: Some("replica-a".into()),
        ..Default::default()
    })
    .unwrap();
    let snap = db.snapshots().last().expect("base snapshot").txn_id;
    db.close().unwrap();
    snap
}

/// Apply random ops on `path` with clock `t + offset`.
fn apply_ops(path: &Path, ops: &[Op], t: u64, offset: i64, who: &str) {
    let mut db = Mnemo::open_with_key(path, &RAW_KEY).unwrap();
    db.__freeze_hlc_clock_for_testing(Some((t as i64 + offset) as u64));
    db.set_author(Some(who.into()));
    let mut n = 0u32;
    for o in ops {
        n += 1;
        let _ = match o {
            Op::Remember(x, v) => {
                let mut m = Memory::new(
                    format!("{who} wrote {x}"),
                    MemoryType::Semantic,
                    vector(100 + n),
                );
                m.metadata.insert(
                    MNEMO_META_VISIBILITY.into(),
                    Value::String(vis_str(*v).into()),
                );
                db.remember(m).map(|_| ())
            }
            Op::Keyed(k, x) => db
                .remember_keyed(
                    Memory::new(
                        format!("key {k} is {x}"),
                        MemoryType::Semantic,
                        vector(200 + n),
                    ),
                    &format!("k{k}"),
                )
                .map(|_| ()),
            Op::Edit(target, x) => {
                let f = facts(&mut db);
                if f.is_empty() {
                    Ok(())
                } else {
                    db.update(
                        &f[*target as usize % f.len()],
                        MemoryPatch {
                            content: Some(format!("edited to {x}")),
                            vector: Some(vector(300 + *x as u32)),
                            ..Default::default()
                        },
                    )
                    .map(|_| ())
                }
            }
            Op::Forget(target) => {
                let f = facts(&mut db);
                if f.is_empty() {
                    Ok(())
                } else {
                    db.delete(&f[*target as usize % f.len()])
                }
            }
            Op::ForgetKeyed(k) => match db
                .history_in(&format!("k{k}"), KeyScope::private_default())
                .ok()
                .and_then(|h| h.first().map(|m| m.id))
            {
                Some(id) => db.delete(&id),
                None => Ok(()),
            },
            Op::EssenceEdit(x) => match of_kind(&mut db, "essence").first() {
                Some(e) => db
                    .essence_update(&e.id, &format!("the item, take {x}"), None)
                    .map(|_| ()),
                None => Ok(()),
            },
            Op::EssenceResolve => match of_kind(&mut db, "essence").first() {
                Some(e) => db.essence_resolve(&e.id).map(|_| ()),
                None => Ok(()),
            },
            Op::TaskAdd(s) => {
                let mut spec = TaskSpec::new(format!("Task {s}"));
                spec.role = Some("worker".into());
                db.task_add(&spec).map(|_| ())
            }
            Op::TaskTake => db.task_next(Some("worker")).map(|_| ()),
            Op::TaskReady => {
                let mine: Vec<String> = db
                    .tasks(None, None)
                    .unwrap()
                    .into_iter()
                    .filter(|t| t.status == "active" && t.owner.as_deref() == Some(who))
                    .map(|t| t.slug)
                    .collect();
                match mine.first() {
                    Some(s) => db.task_update(s, Some("ready"), None, None).map(|_| ()),
                    None => Ok(()),
                }
            }
            Op::TaskBlock => {
                let mine: Vec<String> = db
                    .tasks(None, None)
                    .unwrap()
                    .into_iter()
                    .filter(|t| t.status == "active" && t.owner.as_deref() == Some(who))
                    .map(|t| t.slug)
                    .collect();
                match mine.first() {
                    Some(s) => db.task_update(s, Some("blocked"), None, None).map(|_| ()),
                    None => Ok(()),
                }
            }
            Op::TaskNote(x) => {
                let slugs: Vec<String> = db
                    .tasks(None, None)
                    .unwrap()
                    .into_iter()
                    .map(|t| t.slug)
                    .collect();
                match slugs.first() {
                    Some(s) => db
                        .task_update(s, None, Some(&format!("note {x} from {who}")), None)
                        .map(|_| ()),
                    None => Ok(()),
                }
            }
            Op::Turn(u) => db
                .ingest_thread_with_vectors(
                    "t",
                    &[ThreadTurn {
                        turn_id: format!("u{u}"),
                        role: "user".into(),
                        content: format!("turn {u} from {who}"),
                        timestamp: None,
                    }],
                    &[vector(400 + n)],
                )
                .map(|_| ()),
            Op::ThreadForget => db.thread_forget("t").map(|_| ()),
            Op::OlderRemember(_) | Op::OlderKeyed(..) | Op::OlderForget(_) => {
                db.__write_as_older_build_for_testing(true);
                let r = match o {
                    Op::OlderRemember(x) => db
                        .remember(Memory::new(
                            format!("{who}, older build, wrote {x}"),
                            MemoryType::Semantic,
                            vector(500 + n),
                        ))
                        .map(|_| ()),
                    Op::OlderKeyed(k, x) => db
                        .remember_keyed(
                            Memory::new(
                                format!("key {k} is {x}, older build"),
                                MemoryType::Semantic,
                                vector(600 + n),
                            ),
                            &format!("k{k}"),
                        )
                        .map(|_| ()),
                    Op::OlderForget(target) => {
                        let f = facts(&mut db);
                        if f.is_empty() {
                            Ok(())
                        } else {
                            db.delete(&f[*target as usize % f.len()])
                        }
                    }
                    _ => unreachable!(),
                };
                db.__write_as_older_build_for_testing(false);
                r
            }
        };
    }
    db.flush().unwrap();
    db.close().unwrap();
}

/// Canonical JSON snapshot of all live syncable records sorted by ID.
///
/// `_mnemo.invalid_at` on newly superseded keyed versions is stamped with wall
/// clock seconds at merge time; if two merges cross a wall-clock second
/// boundary, we verify presence equality (`Some` vs `None`) and normalize the
/// timestamp to a sentinel so we never flake on second rollovers while still
/// verifying exact conflict flags, supersession links, HLC stamps, content,
/// vectors, scope, and tombstones.
fn is_local_only(m: &Memory) -> bool {
    matches!(
        m.metadata.get("_mnemo.kind").and_then(Value::as_str),
        Some("claim" | "presence" | "message")
    )
}

fn canonical_records(recs: &[Memory]) -> Vec<Value> {
    let mut sorted: Vec<&Memory> = recs.iter().filter(|m| !is_local_only(m)).collect();
    sorted.sort_by_key(|m| m.id);
    sorted
        .into_iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).unwrap();
            if let Some(obj) = v.as_object_mut() {
                // `accessed_at` / `access_count` are local read-tracking fields.
                obj.remove("accessed_at");
                obj.remove("access_count");
                if let Some(md) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
                    if let Some(inv) = md.get_mut(MNEMO_META_INVALID_AT) {
                        if !inv.is_null() {
                            *inv = Value::String("<invalid_at>".into());
                        }
                    }
                }
            }
            v
        })
        .collect()
}

/// Strip `_mnemo.ver` and `_mnemo.hlc_prev` on keyed versions — mirrors
/// `proptest_merge.rs::unnamed`, used only when a test case includes an
/// `OlderKeyed` op (where a simulated pre-v0.21 build marked a previous key
/// version `_mnemo.superseded_by` in place without updating its `_mnemo.ver`,
/// so a replica that never merges that slot keeps the older stamp while peers
/// that merge it restamp `_mnemo.ver`/`_mnemo.hlc_prev`).
fn unnamed_key_versions(recs: &[Value]) -> Vec<Value> {
    recs.iter()
        .map(|r| {
            let mut r = r.clone();
            if let Some(md) = r.get_mut("metadata").and_then(Value::as_object_mut) {
                if md.contains_key("_mnemo.key") {
                    md.remove("_mnemo.ver");
                    md.remove("_mnemo.hlc_prev");
                }
            }
            r
        })
        .collect()
}

fn has_older_keyed(ops: &[Op]) -> bool {
    ops.iter().any(|o| matches!(o, Op::OlderKeyed(..)))
}

fn record_diff(label_a: &str, a: &[Value], label_b: &str, b: &[Value]) -> String {
    let mut out = format!(
        "\n{label_a} ({} recs) vs {label_b} ({} recs):",
        a.len(),
        b.len()
    );
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let av = a.get(i);
        let bv = b.get(i);
        if av != bv {
            out.push_str(&format!(
                "\n  first diff at index {i}:\n    {label_a}: {av:?}\n    {label_b}: {bv:?}"
            ));
            break;
        }
    }
    out
}

/// Property 1: 2,048-case real `MNSYNC1` envelope pipeline (AEAD + zstd +
/// power-of-two padding + visibility split + chunking + shuffled / duplicate
/// replay across 3 replicas vs `sync::core::merge_states`).
#[derive(Clone, Debug)]
struct FastRecordOp {
    slot: u8,
    content_tag: u8,
    vis: u8,
    hlc_bump: u8,
}

fn fast_op() -> impl Strategy<Value = FastRecordOp> {
    (0u8..6, any::<u8>(), 0u8..3, 0u8..4).prop_map(|(slot, content_tag, vis, hlc_bump)| {
        FastRecordOp {
            slot,
            content_tag,
            vis,
            hlc_bump,
        }
    })
}

fn build_fast_memory(base_id: u128, slot: u8, content: String, vis: &str, hlc: u64) -> Memory {
    let mut m = Memory::new(content, MemoryType::Semantic, vector(slot as u32 + 1));
    m.id = Ulid(base_id + slot as u128);
    m.created_at = 1_700_000_000;
    m.accessed_at = 1_700_000_000;
    m.metadata
        .insert(MNEMO_META_VISIBILITY.into(), Value::String(vis.into()));
    m.metadata.insert("_mnemo.hlc".into(), Value::from(hlc));
    m
}

fn check_envelope_pipeline(
    ops_a: &[FastRecordOp],
    ops_b: &[FastRecordOp],
    ops_c: &[FastRecordOp],
    float_vectors: bool,
    perm: u8,
) -> Result<(), TestCaseError> {
    let group_key = [0x33u8; 32];
    let group_id = [0x11u8; 16];
    let rep_ids = [[0xA1u8; 16], [0xB2u8; 16], [0xC3u8; 16]];
    let base_id: u128 = 0x0190_0000_0000_u128 << 80;
    let now_ms = 1_700_000_100_000u64;

    // Build per-replica records for A, B, C.
    let mut replica_recs: [Vec<Memory>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (idx, ops) in [ops_a, ops_b, ops_c].iter().enumerate() {
        let mut by_slot: BTreeMap<u8, Memory> = BTreeMap::new();
        let mut hlc = now_ms + (idx as u64) * 50;
        for op in *ops {
            hlc += op.hlc_bump as u64 + 1;
            let m = build_fast_memory(
                base_id + (op.slot as u128) * 16,
                op.slot,
                format!("r{idx}-s{}-v{}", op.slot, op.content_tag),
                vis_str(op.vis),
                hlc,
            );
            by_slot.insert(op.slot, m);
        }
        replica_recs[idx] = by_slot.into_values().collect();
    }

    // Seal visibility-split, chunked (<= 2 records per envelope) real MNSYNC1 envelopes.
    let mut wire_envelopes: Vec<(usize, u64, Vec<u8>)> = Vec::new();
    for (idx, recs) in replica_recs.iter().enumerate() {
        let mut by_vis: BTreeMap<&'static str, Vec<Memory>> = BTreeMap::new();
        for m in recs {
            let v = match m
                .metadata
                .get(MNEMO_META_VISIBILITY)
                .and_then(Value::as_str)
            {
                Some("public") => "public",
                Some("private") => "private",
                _ => "team",
            };
            by_vis.entry(v).or_default().push(m.clone());
        }
        let mut seq = 0u64;
        for (vis, group) in by_vis {
            for chunk in group.chunks(2) {
                seq += 1;
                let mut nonce = [0u8; 12];
                nonce[0] = idx as u8;
                nonce[1..9].copy_from_slice(&seq.to_le_bytes());
                let hdr = EnvelopeHeader {
                    version: ENVELOPE_VERSION,
                    flags: ENVELOPE_FLAGS_V1,
                    group_id,
                    key_epoch: 1,
                    replica_id: rep_ids[idx],
                    seq,
                    nonce,
                };
                let payload = EnvelopePayload {
                    schema_version: 1,
                    visibility: vis.into(),
                    embedder: None,
                    dimensions: 4,
                    float_vectors,
                    device_label: Some(format!("dev-{idx}")),
                    since_vector: BTreeMap::new(),
                    records: chunk
                        .iter()
                        .map(|m| EnvelopeRecord::from_memory(m, 4, float_vectors).unwrap())
                        .collect(),
                };
                let sealed = seal_envelope(&hdr, &payload, &group_key).unwrap();
                wire_envelopes.push((idx, seq, sealed.bytes));
            }
        }
    }

    // Open all wire envelopes, verifying power-of-two AEAD integrity and visibility separation.
    let mut opened: Vec<(usize, u64, Vec<Memory>)> = Vec::new();
    for (idx, seq, bytes) in &wire_envelopes {
        let env = open_envelope_bytes(bytes, &group_id, 1, &group_key).unwrap();
        prop_assert_eq!(env.header.replica_id, rep_ids[*idx]);
        prop_assert_eq!(env.header.seq, *seq);
        let mems = env.memories;
        for m in &mems {
            let v = m
                .metadata
                .get(MNEMO_META_VISIBILITY)
                .and_then(Value::as_str)
                .unwrap_or("team");
            prop_assert_eq!(v, env.payload.visibility.as_str());
        }
        opened.push((*idx, *seq, mems));
    }

    // Reference merge directly from opened records (preserving fp16 rounding).
    let hasher = ProdHasher { dims: 4 };
    let mut per_rep_opened: [Vec<Memory>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (idx, _, mems) in &opened {
        per_rep_opened[*idx].extend(mems.iter().cloned());
    }
    let st_a = state_from_memories(&per_rep_opened[0], &[]);
    let st_b = state_from_memories(&per_rep_opened[1], &[]);
    let st_c = state_from_memories(&per_rep_opened[2], &[]);
    let oracle = merge_states(
        &merge_states(&st_a, &st_b, now_ms, &hasher),
        &st_c,
        now_ms,
        &hasher,
    );
    let oracle_json = canonical_records(&memories_from_state(&oracle));

    // Replay opened envelopes in shuffled + duplicated order onto an empty replica.
    let mut delivery = opened.clone();
    if perm & 1 == 1 {
        delivery.reverse();
    }
    if !delivery.is_empty() {
        let rot = (perm as usize) % delivery.len();
        delivery.rotate_left(rot);
        // Duplicate the first and last envelope to exercise idempotent replay.
        let first = delivery[0].clone();
        let last = delivery[delivery.len() - 1].clone();
        delivery.push(first);
        delivery.push(last);
    }

    let mut replayed = state_from_memories(&[], &[]);
    for (_, _, mems) in &delivery {
        let env_state = state_from_memories(mems, &[]);
        replayed = merge_states(&replayed, &env_state, now_ms, &hasher);
    }
    let replayed_json = canonical_records(&memories_from_state(&replayed));

    prop_assert!(
        replayed_json == oracle_json,
        "envelope pipeline replay diverged from oracle:{}",
        record_diff("replayed", &replayed_json, "oracle", &oracle_json)
    );
    Ok(())
}

fn check_two_replica_disk_sync(
    ops_a: &[Op],
    ops_b: &[Op],
    ca: i64,
    cb: i64,
    chunk_bytes: Option<usize>,
) -> Result<(), TestCaseError> {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let oracle_path = tmp.path().join("oracle.mnemo");
    let sync_dir = tmp.path().join("sync");

    let snap_a = seed_base(&a_path);
    {
        let mut a = Mnemo::open_with_key(&a_path, &RAW_KEY).unwrap();
        a.sync_clone(
            &b_path,
            &SyncCloneOptions {
                device_label: Some("replica-b".into()),
            },
        )
        .unwrap();
        a.close().unwrap();
    }
    let snap_b = {
        let b = Mnemo::open_with_key(&b_path, &RAW_KEY).unwrap();
        let s = b.snapshots().last().expect("b base snapshot").txn_id;
        b.close().unwrap();
        s
    };

    let t = wall_ms();
    apply_ops(&a_path, ops_a, t, ca, "worker-a");
    apply_ops(&b_path, ops_b, t, cb, "worker-b");

    // Whole-brain merge_files oracle BEFORE syncing.
    Mnemo::merge_files(
        &a_path,
        MergeSecret::Key(&RAW_KEY),
        &b_path,
        MergeSecret::Key(&RAW_KEY),
        &oracle_path,
        &MergeOptions::default(),
    )
    .unwrap();
    let oracle_json = {
        let mut o = Mnemo::open_with_key(&oracle_path, &RAW_KEY).unwrap();
        let recs = canonical_records(&o.memories().unwrap());
        o.close().unwrap();
        recs
    };

    let folder_opts = SyncFolderOptions {
        export: SyncExportOptions {
            max_chunk_bytes: chunk_bytes,
            ..Default::default()
        },
        import: SyncImportOptions::default(),
    };

    // Two-way incremental folder sync: A -> dir, B <-> dir, A <- dir.
    let mut a = Mnemo::open_with_key(&a_path, &RAW_KEY).unwrap();
    let mut b = Mnemo::open_with_key(&b_path, &RAW_KEY).unwrap();
    a.sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    b.sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    a.sync_folder(Some(&sync_dir), &folder_opts).unwrap();

    // Exact equivalence with merge_files oracle on both replicas!
    // (When an OlderKeyed op mutated a key version in place without restamping
    // `_mnemo.ver`, mirror `proptest_merge.rs::unnamed` on keyed versions.)
    let has_ok = has_older_keyed(ops_a) || has_older_keyed(ops_b);
    let raw_a = canonical_records(&a.memories().unwrap());
    let raw_b = canonical_records(&b.memories().unwrap());
    let (a_json, b_json, oracle_cmp) = if has_ok {
        (
            unnamed_key_versions(&raw_a),
            unnamed_key_versions(&raw_b),
            unnamed_key_versions(&oracle_json),
        )
    } else {
        (raw_a, raw_b, oracle_json)
    };
    prop_assert!(
        a_json == oracle_cmp,
        "replica A diverged from merge_files oracle:{}",
        record_diff("replica-A", &a_json, "oracle", &oracle_cmp)
    );
    prop_assert!(
        b_json == oracle_cmp,
        "replica B diverged from merge_files oracle:{}",
        record_diff("replica-B", &b_json, "oracle", &oracle_cmp)
    );

    // Zero import->export ping-pong on both replicas!
    let a_again = a.sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    let b_again = b.sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    prop_assert_eq!(
        a_again.export.envelopes.len(),
        0,
        "A ping-ponged on re-sync"
    );
    prop_assert_eq!(a_again.export.records_exported, 0, "A re-exported records");
    prop_assert_eq!(
        a_again.import.envelopes_applied,
        0,
        "A re-applied envelopes"
    );
    prop_assert_eq!(
        b_again.export.envelopes.len(),
        0,
        "B ping-ponged on re-sync"
    );
    prop_assert_eq!(b_again.export.records_exported, 0, "B re-exported records");
    prop_assert_eq!(
        b_again.import.envelopes_applied,
        0,
        "B re-applied envelopes"
    );

    // Pre-sync local PITR snapshots survive intact on both replicas!
    prop_assert!(
        a.snapshots().iter().any(|s| s.txn_id == snap_a),
        "A lost pre-sync PITR snapshot {snap_a}"
    );
    prop_assert!(
        b.snapshots().iter().any(|s| s.txn_id == snap_b),
        "B lost pre-sync PITR snapshot {snap_b}"
    );
    a.restore_to(snap_a).unwrap();
    a.close().unwrap();
    b.close().unwrap();
    Ok(())
}

fn check_three_replica_out_of_order_and_replay(
    ops_a: &[Op],
    ops_b: &[Op],
    ops_c: &[Op],
    clocks: [i64; 3],
    order: u8,
) -> Result<(), TestCaseError> {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let c_path = tmp.path().join("c.mnemo");
    let sync_dir = tmp.path().join("sync");

    let snap_a = seed_base(&a_path);
    {
        let mut a = Mnemo::open_with_key(&a_path, &RAW_KEY).unwrap();
        a.sync_clone(
            &b_path,
            &SyncCloneOptions {
                device_label: Some("replica-b".into()),
            },
        )
        .unwrap();
        a.sync_clone(
            &c_path,
            &SyncCloneOptions {
                device_label: Some("replica-c".into()),
            },
        )
        .unwrap();
        a.close().unwrap();
    }
    let snap_b = {
        let b = Mnemo::open_with_key(&b_path, &RAW_KEY).unwrap();
        let s = b.snapshots().last().expect("b snap").txn_id;
        b.close().unwrap();
        s
    };
    let snap_c = {
        let c = Mnemo::open_with_key(&c_path, &RAW_KEY).unwrap();
        let s = c.snapshots().last().expect("c snap").txn_id;
        c.close().unwrap();
        s
    };

    let t = wall_ms();
    apply_ops(&a_path, ops_a, t, clocks[0], "worker-a");
    apply_ops(&b_path, ops_b, t, clocks[1], "worker-b");
    apply_ops(&c_path, ops_c, t, clocks[2], "worker-c");

    // Export all 3 replicas with small chunks to exercise multi-envelope streams.
    let exp_opts = SyncExportOptions {
        max_chunk_bytes: Some(4096),
        ..Default::default()
    };
    let mut a = Mnemo::open_with_key(&a_path, &RAW_KEY).unwrap();
    let mut b = Mnemo::open_with_key(&b_path, &RAW_KEY).unwrap();
    let mut c = Mnemo::open_with_key(&c_path, &RAW_KEY).unwrap();

    let ea = a.sync_export(Some(&sync_dir), &exp_opts).unwrap();
    let eb = b.sync_export(Some(&sync_dir), &exp_opts).unwrap();
    let _ec = c.sync_export(Some(&sync_dir), &exp_opts).unwrap();

    // Out-of-order single-file delivery + duplicate replay onto C:
    // If B emitted >= 2 envelopes, feed the last one first (must report a gap
    // and apply 0), then feed envelopes in ascending order, then replay the
    // first one as a duplicate (must skip cleanly).
    if eb.envelopes.len() >= 2 {
        let last_path = &eb.envelopes.last().unwrap().path;
        let gap_rep = c
            .sync_import(Some(last_path), &SyncImportOptions::default())
            .unwrap();
        prop_assert_eq!(gap_rep.envelopes_applied, 0);
        prop_assert_eq!(gap_rep.gaps.len(), 1);
    }
    if let Some(first_a) = ea.envelopes.first() {
        let r1 = c
            .sync_import(Some(&first_a.path), &SyncImportOptions::default())
            .unwrap();
        prop_assert_eq!(r1.envelopes_applied, 1);
        let dup = c
            .sync_import(Some(&first_a.path), &SyncImportOptions::default())
            .unwrap();
        prop_assert_eq!(dup.envelopes_applied, 0);
        prop_assert_eq!(dup.skipped_applied, 1);
    }

    // Full folder sync in a permuted order so all 3 replicas import everything.
    let folder_opts = SyncFolderOptions {
        export: exp_opts,
        import: SyncImportOptions::default(),
    };
    let mut dbs = [&mut a, &mut b, &mut c];
    let idx_order: [usize; 3] = match order % 6 {
        0 => [0, 1, 2],
        1 => [0, 2, 1],
        2 => [1, 0, 2],
        3 => [1, 2, 0],
        4 => [2, 0, 1],
        _ => [2, 1, 0],
    };
    for &i in &idx_order {
        dbs[i].sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    }
    // Second pass ensures any newly materialized tombstones / follow-ups settle.
    for &i in &idx_order {
        dbs[i].sync_folder(Some(&sync_dir), &folder_opts).unwrap();
    }

    // All 3 replicas must converge to bit-identical live state!
    let has_ok = has_older_keyed(ops_a) || has_older_keyed(ops_b) || has_older_keyed(ops_c);
    let raw_a = canonical_records(&dbs[0].memories().unwrap());
    let raw_b = canonical_records(&dbs[1].memories().unwrap());
    let raw_c = canonical_records(&dbs[2].memories().unwrap());
    let (a_json, b_json, c_json) = if has_ok {
        (
            unnamed_key_versions(&raw_a),
            unnamed_key_versions(&raw_b),
            unnamed_key_versions(&raw_c),
        )
    } else {
        (raw_a, raw_b, raw_c)
    };
    prop_assert!(
        a_json == b_json,
        "A != B after 3-way sync:{}",
        record_diff("A", &a_json, "B", &b_json)
    );
    prop_assert!(
        b_json == c_json,
        "B != C after 3-way sync:{}",
        record_diff("B", &b_json, "C", &c_json)
    );

    // Zero ping-pong on all 3 replicas!
    for (idx, db) in dbs.iter_mut().enumerate() {
        let again = db.sync_folder(Some(&sync_dir), &folder_opts).unwrap();
        prop_assert_eq!(
            again.export.envelopes.len(),
            0,
            "replica {} ping-ponged",
            idx
        );
        prop_assert_eq!(
            again.import.envelopes_applied,
            0,
            "replica {} re-applied",
            idx
        );
    }

    // Local PITR snapshots preserved on all 3 replicas!
    prop_assert!(dbs[0].snapshots().iter().any(|s| s.txn_id == snap_a));
    prop_assert!(dbs[1].snapshots().iter().any(|s| s.txn_id == snap_b));
    prop_assert!(dbs[2].snapshots().iter().any(|s| s.txn_id == snap_c));
    Ok(())
}

#[test]
fn saved_case_forget_plus_older_forget_no_tombstone_of_tombstone() {
    // Regression caught by proptest: when replica A deletes a fact normally
    // (creating a modern tombstone) and replica B deletes the same fact as a
    // pre-v0.21 build (markerless delete -> materialized older_delete_id
    // tombstone on export), `keep_one_tombstone` drops B's older tombstone.
    // Its catalog slot must be purged on flush so subsequent `sync_export` /
    // `merge_files` never fabricates a tombstone-of-a-tombstone.
    check_two_replica_disk_sync(&[Op::Forget(136)], &[Op::OlderForget(100)], 0, 0, None)
        .expect("2-replica Forget + OlderForget");
    check_three_replica_out_of_order_and_replay(
        &[Op::OlderForget(52)],
        &[Op::Forget(112)],
        &[],
        [0, 0, 0],
        8,
    )
    .expect("3-replica OlderForget + Forget");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: env_cases(2048),
        .. ProptestConfig::default()
    })]

    #[test]
    fn prop_envelope_pipeline_2048_convergence_and_replay(
        ops_a in prop::collection::vec(fast_op(), 0..8),
        ops_b in prop::collection::vec(fast_op(), 0..8),
        ops_c in prop::collection::vec(fast_op(), 0..8),
        float_vectors in any::<bool>(),
        perm in any::<u8>(),
    ) {
        check_envelope_pipeline(&ops_a, &ops_b, &ops_c, float_vectors, perm)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: env_cases(32),
        .. ProptestConfig::default()
    })]

    #[test]
    fn prop_two_replica_disk_sync_matches_merge_files(
        ops_a in prop::collection::vec(op(), 0..8),
        ops_b in prop::collection::vec(op(), 0..8),
        ca in clock_offset(),
        cb in clock_offset(),
        chunk_bytes in chunk_opt(),
    ) {
        check_two_replica_disk_sync(&ops_a, &ops_b, ca, cb, chunk_bytes)?;
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: env_cases(24),
        .. ProptestConfig::default()
    })]

    #[test]
    fn prop_three_replica_out_of_order_duplicate_and_chunked_convergence(
        ops_a in prop::collection::vec(op(), 0..6),
        ops_b in prop::collection::vec(op(), 0..6),
        ops_c in prop::collection::vec(op(), 0..6),
        ca in clock_offset(),
        cb in clock_offset(),
        cc in clock_offset(),
        order in any::<u8>(),
    ) {
        check_three_replica_out_of_order_and_replay(&ops_a, &ops_b, &ops_c, [ca, cb, cc], order)?;
    }
}
