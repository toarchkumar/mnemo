//! Integration tests for v0.22.0 step 3: incremental in-place `sync_import`,
//! strictly read-only `sync_import_dry_run`, `sync_folder`, `sync_status`,
//! 3-bucket folder scanning, sequence gaps, self-replica split-brain refusal,
//! bounded-RSS local slicing, HLC monotonicity, scoped `kept_keys`, and
//! BM25/ANN index updates (`RB-021.3..5`, `RB-021.7`, `REV-024.1..3`).

use std::collections::BTreeMap;
use std::fs::File;

use mnemo_engine::{
    seal_envelope, Embedder, EmbedderIdentity, EnvelopeHeader, EnvelopePayload, IndexConfig,
    KdfParams, Memory, MemoryPatch, MemoryType, MergeOptions, MergeSecret, Mnemo, MnemoConfig,
    RecallRequest, SharedOptions, SyncCloneOptions, SyncExportOptions, SyncFolderOptions,
    SyncImportOptions, SyncInitOptions, SyncOriginStatus, ThreadTurn, ENVELOPE_FLAGS_V1,
    ENVELOPE_PAYLOAD_SCHEMA_VERSION, ENVELOPE_VERSION, HLC_AHEAD_NOTICE_MS, MNEMO_META_AUTHOR,
    MNEMO_META_HLC, MNEMO_META_KEY, MNEMO_META_MERGE_CONFLICT, MNEMO_META_TOMBSTONE_OF,
    THREAD_TURN_CHUNK_BYTES,
};
use serde_json::Value;

const PASS: &str = "sync-import-test-pw";
const DIMS: usize = 8;

fn cfg() -> MnemoConfig {
    MnemoConfig {
        dimensions: DIMS,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn vec_for(seed: u32) -> Vec<f32> {
    let mut v: Vec<f32> = (0..DIMS)
        .map(|i| ((seed as f32 + 1.0) * (i as f32 + 1.0) * 0.17).sin())
        .collect();
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    for x in &mut v {
        *x /= norm;
    }
    v
}

struct DummyEmbedder {
    name: String,
    dims: usize,
}

impl Embedder for DummyEmbedder {
    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .enumerate()
            .map(|(i, _)| vec_for(100 + i as u32)[..self.dims].to_vec())
            .collect())
    }

    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: self.name.clone(),
            dimensions: self.dims,
            normalize: true,
            query_convention: String::new(),
        }
    }
}

#[test]
fn two_way_sync_folder_preserves_pitr_snapshots_and_zero_ping_pong() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("macbook-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();
    let root_id = a
        .remember_keyed(
            Memory::new("root fact", MemoryType::Semantic, vec_for(1)),
            "fact.root",
        )
        .unwrap()
        .0;
    a.flush().unwrap();
    a.sync_export(None, &SyncExportOptions::default()).unwrap();

    // Clone A -> B.
    let clone_rep = a
        .sync_clone(
            &b_path,
            &SyncCloneOptions {
                device_label: Some("linux-b".into()),
            },
        )
        .unwrap();

    // Diverge A with local snapshot before sync.
    let a_only = a
        .remember(Memory::new(
            "written on A",
            MemoryType::Semantic,
            vec_for(2),
        ))
        .unwrap();
    a.flush().unwrap();
    let a_pre_sync_snap = a.snapshots().last().unwrap().txn_id;

    // Diverge B with local snapshot before sync.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.sync_set_dir(Some(&sync_dir), false).unwrap();
    let b_only = b
        .remember(
            Memory::new("written on B", MemoryType::Semantic, vec_for(3))
                .with_visibility("private"),
        )
        .unwrap();
    b.flush().unwrap();
    let b_pre_sync_snap = b.snapshots().last().unwrap().txn_id;

    // Sync A -> B -> A.
    let r_a1 = a.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(r_a1.export.envelopes.len(), 1);
    assert_eq!(r_a1.import.envelopes_applied, 0);

    let r_b1 = b.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(r_b1.export.envelopes.len(), 1);
    assert_eq!(r_b1.import.envelopes_applied, 1);
    assert_eq!(r_b1.import.records_added, 1);
    assert!(b.get(&a_only).is_ok());

    let r_a2 = a.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(r_a2.export.envelopes.len(), 0);
    assert_eq!(r_a2.import.envelopes_applied, 1);
    assert_eq!(r_a2.import.records_added, 1);
    assert!(a.get(&b_only).is_ok());

    // Zero ping-pong: syncing B and A again exports 0 envelopes and applies 0.
    let r_b2 = b.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(r_b2.export.envelopes.len(), 0);
    assert_eq!(r_b2.import.envelopes_applied, 0);
    assert!(r_b2.import.skipped_applied >= 1);
    assert_eq!(r_b2.import.skipped_self, 1);

    let r_a3 = a.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(r_a3.export.envelopes.len(), 0);
    assert_eq!(r_a3.import.envelopes_applied, 0);

    // Check peer_labels and sync_status (secret-free!).
    let st_a = a.sync_status(None, false).unwrap().unwrap();
    assert_eq!(st_a.pending_changes, 0);
    assert_eq!(st_a.conflict_count, 0);
    assert_eq!(st_a.origin_status, SyncOriginStatus::Bound);
    assert!(st_a.origin_notice.is_none());
    assert_eq!(
        st_a.peer_labels
            .get(&clone_rep.state.replica_id)
            .and_then(|p| p.label.as_deref()),
        Some("linux-b")
    );
    let (_, gk, _, _) = a.__sync_keys_for_testing().unwrap().unwrap();
    let status_json = serde_json::to_string(&st_a).unwrap();
    assert!(!status_json.contains("group_key"));
    let gk_hex: String = gk.iter().map(|x| format!("{x:02x}")).collect();
    assert!(!status_json.contains(&gk_hex));

    // PITR snapshots survived in-place sync on BOTH A and B!
    assert!(a.snapshots().iter().any(|s| s.txn_id == a_pre_sync_snap));
    assert!(b.snapshots().iter().any(|s| s.txn_id == b_pre_sync_snap));
    a.restore_to(a_pre_sync_snap).unwrap();
    assert!(a.get(&root_id).is_ok());
    assert!(a.get(&a_only).is_ok());
    assert!(a.get(&b_only).is_err());
}

#[test]
fn sequence_gap_stops_one_peer_names_stub_and_other_peers_proceed() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let c_path = tmp.path().join("c.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("host-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();
    a.sync_clone(
        &b_path,
        &SyncCloneOptions {
            device_label: Some("host-b".into()),
        },
    )
    .unwrap();
    a.sync_clone(
        &c_path,
        &SyncCloneOptions {
            device_label: Some("host-c".into()),
        },
    )
    .unwrap();

    // B exports seq 1 and seq 2.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    let b1 = b
        .remember(Memory::new("b-seq-1", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    b.flush().unwrap();
    let b_exp1 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    let b2 = b
        .remember(Memory::new("b-seq-2", MemoryType::Semantic, vec_for(2)))
        .unwrap();
    b.flush().unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    // C exports seq 1.
    let mut c = Mnemo::open(&c_path, PASS).unwrap();
    let c1 = c
        .remember(Memory::new("c-seq-1", MemoryType::Semantic, vec_for(3)))
        .unwrap();
    c.flush().unwrap();
    let c_exp1 = c
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    // Simulate undownloaded iCloud stub replacing B's seq 1!
    let b1_path = b_exp1.envelopes[0].path.clone();
    let b1_saved = std::fs::read(&b1_path).unwrap();
    std::fs::remove_file(&b1_path).unwrap();
    let stub_name = format!(".{}.icloud", b1_path.file_name().unwrap().to_str().unwrap());
    let stub_path = b1_path.parent().unwrap().join(&stub_name);
    std::fs::write(&stub_path, b"icloud-stub").unwrap();

    // A imports: C's seq 1 MUST apply while B stops at gap seq 1 naming the stub.
    let rep = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(rep.envelopes_applied, 1);
    assert!(a.get(&c1).is_ok(), "other peer C must proceed");
    assert!(a.get(&b1).is_err());
    assert!(
        a.get(&b2).is_err(),
        "B seq 2 must not apply past missing seq 1"
    );
    assert_eq!(rep.version_vector.get(&c_exp1.replica_id), Some(&1));
    assert_eq!(rep.version_vector.get(&b_exp1.replica_id), None);
    assert_eq!(rep.gaps.len(), 1);
    assert_eq!(rep.gaps[0].replica_id, b_exp1.replica_id);
    assert_eq!(rep.gaps[0].expected_seq, 1);
    assert_eq!(rep.gaps[0].found_seq, 2);
    assert_eq!(
        rep.gaps[0]
            .matching_pending
            .as_ref()
            .map(|p| p.file_name.as_str()),
        Some(stub_name.as_str())
    );

    // Once iCloud finishes downloading B's seq 1, both seq 1 and seq 2 apply contiguously!
    std::fs::remove_file(&stub_path).unwrap();
    std::fs::write(&b1_path, &b1_saved).unwrap();
    let rep2 = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(rep2.gaps.is_empty());
    assert_eq!(rep2.envelopes_applied, 2);
    assert!(a.get(&b1).is_ok());
    assert!(a.get(&b2).is_ok());
    assert_eq!(rep2.version_vector.get(&b_exp1.replica_id), Some(&2));
}

#[test]
fn self_replica_split_brain_seq_ahead_and_tag_mismatch_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    let init = a.sync_init(&SyncInitOptions::default()).unwrap();
    a.remember(Memory::new("a1", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    a.flush().unwrap();
    let exp = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    let (gid, _, epoch, sync_key) = a.__sync_keys_for_testing().unwrap().unwrap();
    let rep_bytes: [u8; 16] = (0..16)
        .map(|i| u8::from_str_radix(&init.state.replica_id[i * 2..i * 2 + 2], 16).unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();

    // 1. Untampered own seq 1 verifies via self_tags and skips cleanly.
    let ok = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(ok.skipped_self, 1);

    // 2. Self-replica seq > local_seq (split-brain copy exporting under same replica_id) is refused!
    let rogue_hdr = EnvelopeHeader {
        version: ENVELOPE_VERSION,
        flags: ENVELOPE_FLAGS_V1,
        group_id: gid,
        key_epoch: epoch,
        replica_id: rep_bytes,
        seq: 2,
        nonce: [0x55; 12],
    };
    let rogue_payload = EnvelopePayload {
        schema_version: ENVELOPE_PAYLOAD_SCHEMA_VERSION,
        visibility: "team".into(),
        dimensions: DIMS as u32,
        embedder: None,
        float_vectors: false,
        device_label: None,
        since_vector: BTreeMap::new(),
        records: vec![],
    };
    let rogue = seal_envelope(&rogue_hdr, &rogue_payload, &sync_key).unwrap();
    let rogue_path = exp
        .group_dir
        .join(format!("{}-00000002.mnsync", init.state.replica_id));
    std::fs::write(&rogue_path, &rogue.bytes).unwrap();

    let err_ahead = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_ahead.to_string().contains("seq 2 > local_seq 1"),
        "{err_ahead}"
    );
    std::fs::remove_file(&rogue_path).unwrap();

    // 3. Self-replica seq <= local_seq with tampered GCM tag is refused!
    let env1_path = &exp.envelopes[0].path;
    let mut tampered = std::fs::read(env1_path).unwrap();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    std::fs::write(env1_path, &tampered).unwrap();

    let err_tag = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_tag.to_string().contains("self-tag verification"),
        "{err_tag}"
    );
}

#[test]
fn dry_run_is_strictly_read_only_and_burns_no_wal_seq() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();
    a.remember(Memory::new(
        "dry-run fact",
        MemoryType::Semantic,
        vec_for(1),
    ))
    .unwrap();
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.close().unwrap();

    // Snapshot exact bytes of B on disk before read-only dry-run.
    let before_bytes = std::fs::read(&b_path).unwrap();

    let mut b_ro = Mnemo::open_read_only_waiting(&b_path, PASS, SharedOptions::default()).unwrap();
    let dry = b_ro
        .sync_import_dry_run(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.envelopes_applied, 1);
    assert_eq!(dry.records_added, 1);
    assert_eq!(dry.records_updated, 0);
    assert_eq!(dry.records_removed, 0);

    // Also test read-only sync_status on the same read-only handle.
    let st = b_ro.sync_status(Some(&sync_dir), false).unwrap().unwrap();
    assert_eq!(st.pending_remote_envelopes, 1);
    b_ro.close().unwrap();

    let after_bytes = std::fs::read(&b_path).unwrap();
    assert_eq!(
        before_bytes, after_bytes,
        "sync_import_dry_run + sync_status must not modify a single byte or burn wal_seq"
    );

    // SharedMnemo wrappers: dry_run (read window) then real import (write window).
    let mut sh = Mnemo::open_shared(&b_path, PASS, SharedOptions::default()).unwrap();
    let sh_dry = sh
        .sync_import_dry_run(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(sh_dry.dry_run);
    assert_eq!(sh_dry.envelopes_applied, 1);
    assert_eq!(std::fs::read(&b_path).unwrap(), before_bytes);

    let sh_imp = sh
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(!sh_imp.dry_run);
    assert_eq!(sh_imp.envelopes_applied, 1);
    assert_eq!(sh_imp.records_added, 1);
    let sh_st = sh.sync_status(Some(&sync_dir), false).unwrap().unwrap();
    assert_eq!(sh_st.pending_remote_envelopes, 0);
    sh.close().unwrap();
}

#[test]
fn envelope_compat_refusals_embedder_float_vectors_tamper_and_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    // Attach embedder-A to A and export.
    a.set_embedder(DummyEmbedder {
        name: "embed-alpha".into(),
        dims: DIMS,
    })
    .unwrap();
    a.remember(Memory::new("embedded A", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    a.flush().unwrap();
    let exp = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    let env_path = exp.envelopes[0].path.clone();

    // 1. Embedder mismatch refused on B (B has no embedder, A has embed-alpha).
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    let err_emb = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_emb.to_string().contains("embedder mismatch"),
        "{err_emb}"
    );

    // Matching embedder on B allows single-file import!
    b.set_embedder(DummyEmbedder {
        name: "embed-alpha".into(),
        dims: DIMS,
    })
    .unwrap();
    let single = b
        .sync_import(Some(&env_path), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(single.envelopes_applied, 1);
    assert_eq!(single.records_added, 1);

    // 2. File-rename attack (envelope filename claims a different replica_id than header) refused.
    let fake_rep = "ffffffffffffffffffffffffffffffff";
    let renamed_path = exp.group_dir.join(format!("{fake_rep}-00000001.mnsync"));
    std::fs::copy(&env_path, &renamed_path).unwrap();
    let err_ren = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_ren
            .to_string()
            .contains("does not match authenticated header"),
        "{err_ren}"
    );
    std::fs::remove_file(&renamed_path).unwrap();

    // 3. float_vectors mismatch refused (craft envelope with float_vectors = true for an fp16 brain).
    let (gid, _, epoch, sync_key) = a.__sync_keys_for_testing().unwrap().unwrap();
    let fv_hdr = EnvelopeHeader {
        version: ENVELOPE_VERSION,
        flags: ENVELOPE_FLAGS_V1,
        group_id: gid,
        key_epoch: epoch,
        replica_id: [0xee; 16],
        seq: 1,
        nonce: [0x77; 12],
    };
    let fv_payload = EnvelopePayload {
        schema_version: ENVELOPE_PAYLOAD_SCHEMA_VERSION,
        visibility: "team".into(),
        dimensions: DIMS as u32,
        embedder: Some(mnemo_engine::EnvelopeEmbedder {
            name: "embed-alpha".into(),
            dimensions: DIMS,
            normalize: true,
            query_convention: String::new(),
        }),
        float_vectors: true,
        device_label: None,
        since_vector: BTreeMap::new(),
        records: vec![],
    };
    let fv_sealed = seal_envelope(&fv_hdr, &fv_payload, &sync_key).unwrap();
    let fv_path = exp
        .group_dir
        .join("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-00000001.mnsync");
    std::fs::write(&fv_path, &fv_sealed.bytes).unwrap();
    let err_fv = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_fv.to_string().contains("float_vectors mismatch"),
        "{err_fv}"
    );
    std::fs::remove_file(&fv_path).unwrap();

    // 4. Tampered ciphertext fails GCM authentication before decompress.
    let mut bad = fv_sealed.bytes.clone();
    bad[70] ^= 0xff;
    std::fs::write(&fv_path, &bad).unwrap();
    let err_tamper = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap_err();
    assert!(
        err_tamper.to_string().contains("authentication failed"),
        "{err_tamper}"
    );
}

#[test]
fn bounded_local_slice_loads_only_touched_records_and_honors_markerless_deletes() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let merged_oracle = tmp.path().join("oracle.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();

    // Seed 120 unrelated facts so full-brain load would be >120 records.
    for i in 0..120u32 {
        a.remember(Memory::new(
            format!("unrelated filler fact {i}"),
            MemoryType::Semantic,
            vec_for(i),
        ))
        .unwrap();
    }
    // Ensure the touched records land in a later millisecond than the filler
    // facts so the ts48 conflict-copy bucket only catches touched records.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let edit_id = a
        .remember(Memory::new(
            "shared editable",
            MemoryType::Semantic,
            vec_for(200),
        ))
        .unwrap();
    let del_target = a
        .remember(Memory::new(
            "to be markerless deleted",
            MemoryType::Semantic,
            vec_for(201),
        ))
        .unwrap();
    a.remember_keyed(
        Memory::new("slot v1", MemoryType::Semantic, vec_for(202)),
        "slot.k",
    )
    .unwrap();
    // Multi-part turn.
    let long_turn = "x".repeat(THREAD_TURN_CHUNK_BYTES + 2048);
    let turns = vec![ThreadTurn {
        turn_id: "t-1".into(),
        role: "user".into(),
        content: long_turn,
        timestamp: Some(1_700_000_000),
    }];
    let texts = a.ingest_thread_texts("th-1", &turns).unwrap();
    let tvecs: Vec<Vec<f32>> = (0..texts.len()).map(|i| vec_for(210 + i as u32)).collect();
    a.ingest_thread_with_vectors("th-1", &turns, &tvecs)
        .unwrap();
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    // On A: older-build markerless delete of `del_target` + concurrent edit of `edit_id`.
    a.__write_as_older_build_for_testing(true);
    a.delete(&del_target).unwrap();
    a.flush().unwrap();
    a.__write_as_older_build_for_testing(false);
    a.update(
        &edit_id,
        MemoryPatch {
            content: Some("edited on A".into()),
            vector: Some(vec_for(301)),
            ..Default::default()
        },
    )
    .unwrap();
    a.flush().unwrap();

    // On B: edit `edit_id`, edit `del_target`, update `slot.k`, export.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.update(
        &edit_id,
        MemoryPatch {
            content: Some("edited on B".into()),
            vector: Some(vec_for(302)),
            ..Default::default()
        },
    )
    .unwrap();
    b.update(
        &del_target,
        MemoryPatch {
            content: Some("edited on B after A deleted".into()),
            vector: Some(vec_for(303)),
            ..Default::default()
        },
    )
    .unwrap();
    b.remember_keyed(
        Memory::new("slot v2 on B", MemoryType::Semantic, vec_for(205)),
        "slot.k",
    )
    .unwrap();
    b.flush().unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    // Compare against whole-brain Mnemo::merge_files BEFORE applying to A.
    a.flush().unwrap();
    a.close().unwrap();
    b.close().unwrap();
    Mnemo::merge_files(
        &a_path,
        MergeSecret::Passphrase(PASS),
        &b_path,
        MergeSecret::Passphrase(PASS),
        &merged_oracle,
        &MergeOptions::default(),
    )
    .unwrap();

    // Now incrementally import B into A!
    let mut a = Mnemo::open(&a_path, PASS).unwrap();
    let dry = a
        .sync_import_dry_run(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(
        dry.local_slice_loaded < 15,
        "bounded-RSS slice must NOT load all 120 unrelated facts; loaded {}",
        dry.local_slice_loaded
    );

    let imp = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(imp.local_slice_loaded < 15);
    assert_eq!(
        imp.conflicts_detected, 1,
        "concurrent edit of edit_id flags 1 conflict"
    );
    // Markerless-deleted record must stay deleted even though B edited it!
    assert!(a.get(&del_target).is_err());

    // Exact live-state & conflict-flag equivalence with merge_files oracle!
    let mut oracle = Mnemo::open(&merged_oracle, PASS).unwrap();
    let mut a_mems = a.memories().unwrap();
    let mut o_mems = oracle.memories().unwrap();
    a_mems.sort_by_key(|m| m.id);
    o_mems.sort_by_key(|m| m.id);
    assert_eq!(a_mems.len(), o_mems.len());
    for (am, om) in a_mems.iter().zip(o_mems.iter()) {
        assert_eq!(am.id, om.id);
        assert_eq!(am.content, om.content);
        assert_eq!(am.metadata, om.metadata);
        assert_eq!(am.scope, om.scope);
        assert_eq!(am.memory_type, om.memory_type);
    }
}

#[test]
fn hlc_last_advances_monotonically_and_emits_clock_ahead_notice() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    // B's clock is strictly past HLC_AHEAD_NOTICE_MS ahead of A's clock.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.__set_hlc_offset_for_testing(HLC_AHEAD_NOTICE_MS as i64 + 3_600_000);
    let b_id = b
        .remember(Memory::new("future fact", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    b.flush().unwrap();
    let b_hlc = b.get(&b_id).unwrap().metadata[MNEMO_META_HLC]
        .as_u64()
        .unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    let imp = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(
        imp.notices
            .iter()
            .any(|n| n.contains("ahead of this computer's clock")),
        "expected HLC_AHEAD_NOTICE_MS notice, got {:?}",
        imp.notices
    );

    // Next local write on A (same handle) must have _mnemo.hlc > b_hlc!
    let a_after = a
        .remember(Memory::new(
            "after import",
            MemoryType::Semantic,
            vec_for(2),
        ))
        .unwrap();
    a.flush().unwrap();
    let a_hlc = a.get(&a_after).unwrap().metadata[MNEMO_META_HLC]
        .as_u64()
        .unwrap();
    assert!(
        a_hlc > b_hlc,
        "local write HLC ({a_hlc}) must strictly exceed imported HLC ({b_hlc})"
    );
}

#[test]
fn three_bucket_folder_scan_and_sync_status_proactive_banner_and_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let raw_copy = tmp.path().join("raw_copy.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    let init = a
        .sync_init(&SyncInitOptions {
            device_label: Some("mac-pro".into()),
            default_dir: Some(sync_dir.clone()),
            allow_git_repo: false,
        })
        .unwrap();
    a.remember(Memory::new(
        "pending local fact",
        MemoryType::Semantic,
        vec_for(1),
    ))
    .unwrap();
    a.flush().unwrap();

    // Populate sync folder with all 3 buckets.
    let gdir = sync_dir.join(&init.state.group_prefix);
    std::fs::create_dir_all(&gdir).unwrap();
    std::fs::write(gdir.join(".DS_Store"), b"mac").unwrap();
    std::fs::write(gdir.join("Thumbs.db"), b"win").unwrap();
    std::fs::write(
        gdir.join(".11111111111111111111111111111111-00000001.mnsync.icloud"),
        b"stub",
    )
    .unwrap();
    std::fs::write(
        gdir.join("11111111111111111111111111111111-00000001 2.mnsync"),
        b"dup",
    )
    .unwrap();

    let st = a.sync_status(None, false).unwrap().unwrap();
    assert_eq!(st.pending_changes, 1);
    assert_eq!(st.pending_files.len(), 1);
    assert_eq!(st.conflict_copies.len(), 1);
    assert_eq!(st.origin_status, SyncOriginStatus::Bound);
    a.close().unwrap();

    // Raw copy surfaces proactive copy/move banner in sync_status!
    std::fs::copy(&a_path, &raw_copy).unwrap();
    let mut c = Mnemo::open(&raw_copy, PASS).unwrap();
    let cst = c.sync_status(None, false).unwrap().unwrap();
    assert_eq!(cst.origin_status, SyncOriginStatus::Mismatch);
    let banner = cst.origin_notice.as_deref().unwrap_or("");
    assert!(
        banner.contains("new-replica") && banner.contains("rebind"),
        "{banner}"
    );
}

#[test]
fn scoped_kept_keys_avoids_false_positives_and_reports_true_concurrent_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();
    let v1 = a
        .remember_keyed(Memory::new("v1", MemoryType::Semantic, vec_for(1)), "k.sc")
        .unwrap()
        .0;
    let v2 = a
        .remember_keyed(Memory::new("v2", MemoryType::Semantic, vec_for(2)), "k.sc")
        .unwrap()
        .0;
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    // Case 1: B deletes old superseded v1 while both already have v2 -> NO false kept_keys!
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.delete(&v1).unwrap();
    b.flush().unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    let imp1 = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert!(
        imp1.kept_keys.is_empty(),
        "deleting old superseded v1 when v2 is already synced must not false-report kept_keys: {:?}",
        imp1.kept_keys
    );

    // Case 2: A writes concurrent v3 (unexported) while B deletes v2 -> reports kept_keys for k.sc!
    let v3 = a
        .remember_keyed(
            Memory::new("v3 on A", MemoryType::Semantic, vec_for(3)),
            "k.sc",
        )
        .unwrap()
        .0;
    a.flush().unwrap();

    b.delete(&v2).unwrap();
    b.flush().unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    let imp2 = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp2.kept_keys.len(), 1);
    assert_eq!(imp2.kept_keys[0].key, "k.sc");
    assert_eq!(imp2.kept_keys[0].kept_id, v3.to_string());
    assert_eq!(imp2.kept_keys[0].deleted_id, v2.to_string());
    assert!(a.get(&v3).is_ok());
    assert!(a.get(&v2).is_err());
    // Ensure MNEMO_META_KEY / MNEMO_META_TOMBSTONE_OF / File are exercised cleanly.
    let tombs: Vec<_> = a
        .memories()
        .unwrap()
        .into_iter()
        .filter(|m| {
            m.metadata
                .get(MNEMO_META_TOMBSTONE_OF)
                .and_then(Value::as_str)
                == Some(&v2.to_string())
        })
        .collect();
    assert_eq!(tombs.len(), 1);
    assert_eq!(
        a.get(&v3).unwrap().metadata[MNEMO_META_KEY].as_str(),
        Some("k.sc")
    );
    let _ = File::open(&a_path).unwrap();
}

#[test]
fn bm25_and_ann_index_stay_searchable_after_sync_import() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions::default()).unwrap();
    for i in 0..40u32 {
        a.remember(Memory::new(
            format!("baseline record number {i}"),
            MemoryType::Semantic,
            vec_for(i),
        ))
        .unwrap();
    }
    a.flush().unwrap();
    a.build_index_with(IndexConfig::default()).unwrap();
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    let needle_vec = vec_for(999);
    let needle_id = b
        .remember(Memory::new(
            "unique_sync_quantum_zirconium_token",
            MemoryType::Semantic,
            needle_vec.clone(),
        ))
        .unwrap();
    b.flush().unwrap();
    b.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();

    let imp = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp.records_added, 1);

    // Keyword (BM25) recall finds the newly imported record immediately.
    let kw_hits = a
        .recall(&RecallRequest::keywords_only(
            "unique_sync_quantum_zirconium_token",
        ))
        .unwrap();
    assert!(
        kw_hits.iter().any(|h| h.memory.id == needle_id),
        "BM25 keyword recall must find imported record"
    );

    // Vector (ANN) recall finds the newly imported record immediately.
    let vec_hits = a.recall(&RecallRequest::new(needle_vec).top_k(5)).unwrap();
    assert!(
        vec_hits.iter().any(|h| h.memory.id == needle_id),
        "vector/ANN recall must find imported record"
    );
}

#[test]
fn shared_mnemo_sync_wrappers_and_status_edge_cases() {
    use mnemo_engine::SharedOptions;

    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    // Uninitialized brain returns Ok(None) from sync_status.
    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    assert!(a.sync_status(None, false).unwrap().is_none());
    // Refuses sync_import when not initialized.
    assert!(a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .is_err());

    let fact_id = a
        .remember(Memory::new("shared base", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    for i in 10..15u32 {
        a.remember(Memory::new(
            format!("filler {i}"),
            MemoryType::Semantic,
            vec_for(i),
        ))
        .unwrap();
    }
    a.flush().unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("host-a".into()),
        ..Default::default()
    })
    .unwrap();
    a.sync_set_dir(Some(&sync_dir), false).unwrap();
    a.sync_export(None, &SyncExportOptions::default()).unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();
    a.close().unwrap();

    // Open B via SharedMnemo and verify all 4 SharedMnemo sync wrappers.
    let mut sb = Mnemo::open_shared(&b_path, PASS, SharedOptions::default()).unwrap();
    sb.sync_set_dir(Some(&sync_dir), false).unwrap();
    let st_b = sb
        .sync_status(None, false)
        .unwrap()
        .expect("sync status present");
    assert_eq!(st_b.pending_changes, 0);

    // Write on A, export, then verify SharedMnemo::sync_import_dry_run + sync_import + sync_folder.
    let mut sa = Mnemo::open_shared(&a_path, PASS, SharedOptions::default()).unwrap();
    sa.write(|db| {
        db.remember(Memory::new(
            "from shared A",
            MemoryType::Semantic,
            vec_for(2),
        ))?;
        db.flush()
    })
    .unwrap();
    let st_a = sa.sync_status(None, false).unwrap().unwrap();
    assert_eq!(st_a.pending_changes, 1);

    let fa = sa.sync_folder(None, &SyncFolderOptions::default()).unwrap();
    assert_eq!(fa.export.envelopes.len(), 1);

    let dry = sb
        .sync_import_dry_run(None, &SyncImportOptions::default())
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.envelopes_applied, 1);
    assert_eq!(dry.records_added, 1);

    let imp = sb.sync_import(None, &SyncImportOptions::default()).unwrap();
    assert!(!imp.dry_run);
    assert_eq!(imp.envelopes_applied, 1);
    assert_eq!(imp.records_added, 1);

    // Markerless delete on B increments pending_changes in read-only sync_status.
    sb.write(|db| {
        db.__write_as_older_build_for_testing(true);
        db.delete(&fact_id)?;
        db.__write_as_older_build_for_testing(false);
        db.flush()
    })
    .unwrap();
    let st_b2 = sb.sync_status(None, false).unwrap().unwrap();
    assert!(
        st_b2.pending_changes >= 1,
        "markerless delete must count as pending change"
    );

    // Read-only handle refuses mutating sync_import.
    let mut ro = Mnemo::open_read_only(&a_path, PASS).unwrap();
    assert!(ro
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .is_err());
    // Read-only handle succeeds on sync_status.
    assert!(ro.sync_status(None, false).unwrap().is_some());
}

#[test]
fn sync_import_tasks_findings_turns_manifests_kept_keys_and_status_gaps() {
    use mnemo_engine::{FindingFilter, FindingSpec, KeyScope, TaskSpec, ThreadTurn};

    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.remember(Memory::scaffold_manifest(8)).unwrap();
    a.set_author(Some("planner-a".into()));
    let mut tspec = TaskSpec::new("Sync task");
    tspec.role = Some("worker".into());
    a.task_add(&tspec).unwrap();
    let fspec = FindingSpec::new("RB-099.1", "CORRECTNESS", "HIGH", "Test finding");
    a.finding_add(&fspec).unwrap();
    a.remember_keyed(
        Memory::new("slot-case1 v1", MemoryType::Semantic, vec_for(10)),
        "slot.case1",
    )
    .unwrap();
    let turns = vec![ThreadTurn {
        turn_id: "t-1".into(),
        role: "user".into(),
        content: "initial thread turn".into(),
        timestamp: Some(1_700_000_000),
    }];
    a.ingest_thread_with_vectors("th-sync", &turns, &[vec_for(11)])
        .unwrap();
    a.flush().unwrap();

    a.sync_init(&SyncInitOptions {
        device_label: Some("node-a".into()),
        ..Default::default()
    })
    .unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.sync_clone(
        &b_path,
        &SyncCloneOptions {
            device_label: Some("node-b".into()),
        },
    )
    .unwrap();

    // Local A deletes slot.case1 (creating a local keyed tombstone).
    let slot_id = a
        .history_in("slot.case1", KeyScope::private_default())
        .unwrap()[0]
        .id;
    a.delete(&slot_id).unwrap();
    a.flush().unwrap();

    // Peer B concurrently updates task, finding, thread, and writes a NEW live slot.case1
    // across 2 separate envelopes (seq 1 and seq 2) + seq 4 with an iCloud stub for seq 3.
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.set_author(Some("worker-b".into()));
    b.task_next(Some("worker")).unwrap();
    b.finding_triage("RB-099.1", "accepted", "triaged on B")
        .unwrap();
    b.remember_keyed(
        Memory::new(
            "slot-case1 v2 concurrent on B",
            MemoryType::Semantic,
            vec_for(12),
        ),
        "slot.case1",
    )
    .unwrap();
    b.flush().unwrap();
    let eb1 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(eb1.envelopes.len(), 1);

    // Second envelope from B: add turn 2 to th-sync.
    let turns2 = vec![ThreadTurn {
        turn_id: "t-2".into(),
        role: "assistant".into(),
        content: "reply turn from B".into(),
        timestamp: Some(1_700_000_010),
    }];
    b.ingest_thread_with_vectors("th-sync", &turns2, &[vec_for(13)])
        .unwrap();
    b.flush().unwrap();
    let eb2 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(eb2.envelopes.len(), 1);

    // Third & fourth envelopes from B: remove seq 3 and leave an iCloud stub for seq 3.
    b.remember(Memory::new("seq3 fact", MemoryType::Semantic, vec_for(14)))
        .unwrap();
    b.flush().unwrap();
    let eb3 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    b.remember(Memory::new("seq4 fact", MemoryType::Semantic, vec_for(15)))
        .unwrap();
    b.flush().unwrap();
    let eb4 = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    let seq3_path = eb3.envelopes[0].path.clone();
    let seq3_name = seq3_path.file_name().unwrap().to_str().unwrap().to_string();
    std::fs::remove_file(&seq3_path).unwrap();
    std::fs::write(
        seq3_path
            .parent()
            .unwrap()
            .join(format!(".{seq3_name}.icloud")),
        b"stub",
    )
    .unwrap();
    assert_eq!(eb4.envelopes.len(), 1);

    // Check sync_status detects 2 ready remote envelopes (seq 1 & 2) AND a gap at seq 3
    // with matching_pending pointing to the iCloud stub!
    let status = a
        .sync_status(Some(&sync_dir), false)
        .unwrap()
        .expect("status");
    assert_eq!(status.pending_remote_envelopes, 2);
    assert_eq!(status.gaps.len(), 1);
    assert_eq!(status.gaps[0].expected_seq, 3);
    assert_eq!(status.gaps[0].found_seq, 4);
    assert!(status.gaps[0].matching_pending.is_some());

    // Passing the group subdirectory directly also works (resolve_group_dir).
    let group_dir = eb1.group_dir.clone();
    let imp = a
        .sync_import(Some(&group_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp.envelopes_applied, 2);
    assert_eq!(imp.gaps.len(), 1);
    assert_eq!(imp.gaps[0].expected_seq, 3);
    assert!(imp.gaps[0].matching_pending.is_some());
    // Case 1 kept_keys: A had a local tombstone for slot.case1 and B brought a concurrent live version!
    assert_eq!(
        imp.kept_keys.len(),
        1,
        "expected Case 1 kept_key for slot.case1, got {:?}",
        imp.kept_keys
    );
    assert_eq!(imp.kept_keys[0].key, "slot.case1");
    assert!(imp.records_added >= 2);
    assert!(imp.records_updated >= 2);

    // Verify task, finding, and thread turn all converged on A.
    let tasks = a.tasks(None, None).unwrap();
    assert_eq!(tasks[0].status, "active");
    let findings = a.findings(&FindingFilter::default()).unwrap();
    assert_eq!(findings[0].status, "accepted");
    let exported = a.thread_export("th-sync").unwrap();
    assert_eq!(exported.len(), 2);
    assert!(a.notices().is_empty());
}

/// RB-022.1: `put_existing` during `sync_import` must preserve `m.metadata`
/// verbatim regardless of `self.author` (`set_author` / `MNEMO_AGENT`), so
/// author-less peer records and pristine conflict copies never get stamped with
/// the importer's author, replicas converge to identical metadata, and
/// `pending_changes == 0` with zero ping-pong.
#[test]
fn rb022_1_set_author_does_not_mutate_imported_records_or_conflict_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    // Seed shared baseline with no author set.
    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("mac-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();
    let shared_id = a
        .remember(Memory::new("base value", MemoryType::Semantic, vec_for(1)))
        .unwrap();
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();
    a.close().unwrap();

    // Open both replicas with distinct `set_author` values active.
    let mut a = Mnemo::open(&a_path, PASS).unwrap();
    a.set_author(Some("agent-a".into()));
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.set_author(Some("agent-b".into()));

    // Concurrent edits to `shared_id` (will synthesize a pristine conflict copy
    // without `_mnemo.author`), plus an author-less record created on B and an
    // authored record created on A.
    a.update(
        &shared_id,
        MemoryPatch {
            content: Some("edit from agent-a".into()),
            vector: Some(vec_for(51)),
            ..Default::default()
        },
    )
    .unwrap();
    let a_authored_id = a
        .remember(Memory::new(
            "authored by agent-a",
            MemoryType::Semantic,
            vec_for(2),
        ))
        .unwrap();
    a.flush().unwrap();

    b.update(
        &shared_id,
        MemoryPatch {
            content: Some("edit from agent-b".into()),
            vector: Some(vec_for(52)),
            ..Default::default()
        },
    )
    .unwrap();
    b.set_author(None);
    let b_authorless_id = b
        .remember(Memory::new(
            "peer record without author",
            MemoryType::Semantic,
            vec_for(3),
        ))
        .unwrap();
    b.set_author(Some("agent-b".into()));
    b.flush().unwrap();

    // Round-trip sync_folder with `set_author` active on both handles.
    a.sync_folder(Some(&sync_dir), &SyncFolderOptions::default())
        .unwrap();
    b.sync_folder(Some(&sync_dir), &SyncFolderOptions::default())
        .unwrap();
    a.sync_folder(Some(&sync_dir), &SyncFolderOptions::default())
        .unwrap();

    // Both replicas report pending_changes == 0 and export 0 envelopes on re-sync.
    assert_eq!(
        a.sync_status(Some(&sync_dir), false)
            .unwrap()
            .unwrap()
            .pending_changes,
        0
    );
    assert_eq!(
        b.sync_status(Some(&sync_dir), false)
            .unwrap()
            .unwrap()
            .pending_changes,
        0
    );
    let ping_a = a
        .sync_folder(Some(&sync_dir), &SyncFolderOptions::default())
        .unwrap();
    let ping_b = b
        .sync_folder(Some(&sync_dir), &SyncFolderOptions::default())
        .unwrap();
    assert!(ping_a.export.envelopes.is_empty());
    assert!(ping_b.export.envelopes.is_empty());

    // Exact metadata equality across every live record on A and B.
    let mut a_mems = a.memories().unwrap();
    let mut b_mems = b.memories().unwrap();
    a_mems.sort_by_key(|m| m.id);
    b_mems.sort_by_key(|m| m.id);
    assert_eq!(a_mems.len(), b_mems.len());
    for (ma, mb) in a_mems.iter().zip(b_mems.iter()) {
        assert_eq!(ma.id, mb.id);
        assert_eq!(ma.content, mb.content);
        assert_eq!(
            ma.metadata, mb.metadata,
            "metadata diverged for record {}",
            ma.id
        );
    }

    // Verify author preservation invariants specifically:
    // 1. Author-less peer record still has NO `_mnemo.author` on A.
    assert!(
        !a.get(&b_authorless_id)
            .unwrap()
            .metadata
            .contains_key(MNEMO_META_AUTHOR),
        "author-less peer record must not be stamped with importer's author"
    );
    // 2. Authored record from A keeps `agent-a` on B.
    assert_eq!(
        b.get(&a_authored_id)
            .unwrap()
            .metadata
            .get(MNEMO_META_AUTHOR)
            .and_then(Value::as_str),
        Some("agent-a")
    );
    // 3. Pristine conflict copy has NO `_mnemo.author` on either replica.
    let conflict_copies: Vec<_> = a_mems
        .iter()
        .filter(|m| {
            m.id != shared_id
                && m.metadata
                    .get(MNEMO_META_MERGE_CONFLICT)
                    .and_then(Value::as_bool)
                    == Some(true)
        })
        .collect();
    assert_eq!(conflict_copies.len(), 1);
    assert!(
        !conflict_copies[0].metadata.contains_key(MNEMO_META_AUTHOR),
        "pristine conflict copy must not be stamped with importer's author: {:?}",
        conflict_copies[0].metadata
    );
}

/// RB-022.3: when Replica B has an unmaterialized older-build markerless delete
/// of record `F` and runs `sync_import` BEFORE `sync_export` on an envelope
/// from Replica A that edits `F`, the synthesized `older_delete_id(F)`
/// tombstone must NOT be marked as already `imported`, so `b.sync_export()`
/// delivers the tombstone and `a.sync_import()` converges to deleted.
#[test]
fn rb022_3_older_markerless_delete_sync_import_before_export_propagates_to_peer() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.mnemo");
    let b_path = tmp.path().join("b.mnemo");
    let sync_dir = tmp.path().join("sync");

    let mut a = Mnemo::create(&a_path, PASS, cfg()).unwrap();
    a.sync_init(&SyncInitOptions {
        device_label: Some("mac-a".into()),
        default_dir: Some(sync_dir.clone()),
        allow_git_repo: false,
    })
    .unwrap();
    let target_id = a
        .remember(Memory::new(
            "target to delete",
            MemoryType::Semantic,
            vec_for(1),
        ))
        .unwrap();
    // Keep >8 live records so markerless delete on B stays below compact_tombstones threshold.
    for i in 0..10u32 {
        a.remember(Memory::new(
            format!("filler {i}"),
            MemoryType::Semantic,
            vec_for(10 + i),
        ))
        .unwrap();
    }
    a.flush().unwrap();
    a.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    a.sync_clone(&b_path, &SyncCloneOptions::default()).unwrap();

    // B performs an older-build markerless delete of `target_id` (no live tombstone).
    let mut b = Mnemo::open(&b_path, PASS).unwrap();
    b.__write_as_older_build_for_testing(true);
    b.delete(&target_id).unwrap();
    b.__write_as_older_build_for_testing(false);
    b.flush().unwrap();
    assert!(b.get(&target_id).is_err());

    // A concurrently edits `target_id` and exports BEFORE B exports.
    a.update(
        &target_id,
        MemoryPatch {
            content: Some("edited on A".into()),
            vector: Some(vec_for(53)),
            ..Default::default()
        },
    )
    .unwrap();
    a.flush().unwrap();
    let ea = a
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(ea.envelopes.len(), 1);

    // B runs `sync_import` BEFORE `sync_export`!
    let imp_b = b
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp_b.envelopes_applied, 1);
    assert!(
        b.get(&target_id).is_err(),
        "B must stay deleted after importing A's concurrent edit"
    );

    // Synthesized older_delete_id tombstone must still be pending export on B!
    assert!(
        b.sync_status(Some(&sync_dir), false)
            .unwrap()
            .unwrap()
            .pending_changes
            >= 1,
        "synthesized older_delete_id tombstone must not be marked imported"
    );

    // B exports the tombstone -> A imports it -> A converges to deleted too!
    let eb = b
        .sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    assert_eq!(
        eb.envelopes.len(),
        1,
        "B must export synthesized older_delete_id tombstone to peer"
    );

    let imp_a = a
        .sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    assert_eq!(imp_a.envelopes_applied, 1);
    assert!(
        a.get(&target_id).is_err(),
        "A must converge to deleted after importing B's tombstone"
    );
    assert_eq!(
        a.sync_status(Some(&sync_dir), false)
            .unwrap()
            .unwrap()
            .pending_changes,
        0
    );
    assert_eq!(
        b.sync_status(Some(&sync_dir), false)
            .unwrap()
            .unwrap()
            .pending_changes,
        0
    );
}
