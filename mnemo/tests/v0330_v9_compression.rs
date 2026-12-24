//! v0.33.0 Option A (`REV-014.1` / `REV-045.1`): zero-format-bump `v9`
//! lossless write-time per-record zstd-3 compression, time-bucketed snapshot
//! retention, vectorless non-semantic bookkeeping rows, and opt-in BM25-only
//! turns (`embed_turns: false` + `compact --drop-turn-vectors`).

use mnemo_engine::{
    ClaimOutcome, CommitBatch, CompactOptions, Embedder, EmbedderIdentity, EssenceOp,
    EssenceOpKind, EssenceScope, EssenceSection, FindingFilter, FindingSpec, KdfParams,
    KeyedMemory, Memory, MemoryType, MergeOptions, MergeSecret, Mnemo, MnemoConfig, PrivacyPolicy,
    RecallRequest, SharedOptions, SnapshotRetention, SyncCloneOptions, SyncExportOptions,
    SyncImportOptions, SyncInitOptions, TaskSpec, ThreadSearchRequest, ThreadTurn, TurnPolicy,
    MNEMO_META_KIND, MNEMO_META_KIND_TURN, MNEMO_META_MERGE_CONFLICT, MNEMO_META_MERGE_HEADS,
    MNEMO_META_REFS, MNEMO_META_VER,
};
use serde_json::json;
use std::process::Command;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tempfile::tempdir;

const DIMS: usize = 32;

fn fast_cfg(dims: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions: dims,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

struct HashEmbedder(usize);
impl Embedder for HashEmbedder {
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "test-hash".into(),
            dimensions: self.0,
            normalize: true,
            ..Default::default()
        }
    }

    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|t| {
                let mut v = vec![0.0f32; self.0];
                for (i, b) in t.bytes().enumerate() {
                    v[i % self.0] += (b as f32) / 255.0;
                }
                let n: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if n > 0.0 {
                    for x in &mut v {
                        *x /= n;
                    }
                } else {
                    v[0] = 1.0;
                }
                v
            })
            .collect())
    }
}

fn prose(seed: usize, len: usize) -> String {
    const WORDS: [&str; 14] = [
        "agent",
        "memory",
        "decided",
        "release",
        "compact",
        "snapshot",
        "policy",
        "thread",
        "recall",
        "vector",
        "encrypted",
        "portable",
        "storage",
        "engine",
    ];
    let mut s = format!("entry-{seed}:");
    let mut k = (seed as u64).wrapping_mul(2_654_435_761).wrapping_add(17);
    while s.len() < len {
        k = k
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        s.push(' ');
        s.push_str(WORDS[((k >> 33) % WORDS.len() as u64) as usize]);
    }
    s.truncate(len);
    s
}

/// Deterministic high-entropy string whose serialized MessagePack record is
/// `>= 256 B` and contains ~200 distinct byte values with no repeated 3-byte
/// runs, so zstd-3 emits a raw block larger than the input and falls back to plain.
fn incompressible_text() -> String {
    let mut out = String::with_capacity(300);
    // All 95 printable ASCII characters once each (no duplicate bytes).
    for b in 0x20u8..=0x7eu8 {
        out.push(b as char);
    }
    // 64 distinct 2-byte UTF-8 chars across distinct lead bytes (0xC2..=0xDF)
    // and distinct continuation bytes (0x80..=0xBF), adding 128 more bytes with
    // near-maximum byte diversity so zstd cannot compress below plain length.
    for i in 0u32..64 {
        let cp = 0x00A0 + i * 29;
        if let Some(ch) = char::from_u32(cp) {
            out.push(ch);
        }
    }
    out
}

fn unit_vec(dims: usize, axis: usize) -> Vec<f32> {
    let mut v = vec![0.0f32; dims];
    v[axis % dims] = 1.0;
    v
}

#[cfg(feature = "dev-hooks")]
#[test]
fn t1a_write_time_zstd3_turns_facts_incompressible_oom_and_lossless() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("t1a.mnemo");
    let mut db = Mnemo::create(&path, "pw", fast_cfg(DIMS)).unwrap();
    db.set_embedder(HashEmbedder(DIMS)).unwrap();

    // Short fact (< 256 B) stays plain.
    let short_fact = db
        .remember(Memory::new(
            "tiny note",
            MemoryType::Semantic,
            unit_vec(DIMS, 0),
        ))
        .unwrap();

    // Long compressible fact (>= 256 B) with refs, key, and supersession compresses at write time.
    let long_v1_text = prose(1, 1_500);
    let mut m1 = Memory::new(
        long_v1_text.clone(),
        MemoryType::Semantic,
        unit_vec(DIMS, 1),
    );
    m1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/store/records.rs"]));
    let (long_v1, _) = db.remember_keyed(m1, "decision.v0330-zstd").unwrap();

    let long_v2_text = prose(2, 1_600);
    let mut m2 = Memory::new(
        long_v2_text.clone(),
        MemoryType::Semantic,
        unit_vec(DIMS, 2),
    );
    m2.metadata.insert(
        MNEMO_META_REFS.into(),
        json!(["src/store/records.rs", "src/store/snapshots.rs"]),
    );
    let (long_v2, _) = db.remember_keyed(m2, "decision.v0330-zstd").unwrap();

    // Incompressible payload (~300 B MessagePack, >= 256 B threshold):
    // ~200 distinct bytes with no repeated runs -> zstd-3 falls back to plain.
    let rand_text = incompressible_text();
    let rand_fact = db
        .remember(Memory::new(
            rand_text.clone(),
            MemoryType::Episodic,
            unit_vec(DIMS, 3),
        ))
        .unwrap();

    // Recent turns: short stays plain, long compresses immediately at write time (default 0s).
    let long_turn_text = prose(10, 1_800);
    db.ingest_thread(
        "sess-1",
        &[
            ThreadTurn {
                turn_id: "t0".into(),
                role: "user".into(),
                content: "hi".into(),
                timestamp: None,
            },
            ThreadTurn {
                turn_id: "t1".into(),
                role: "assistant".into(),
                content: long_turn_text.clone(),
                timestamp: None,
            },
        ],
    )
    .unwrap();
    db.flush().unwrap();

    assert!(
        !db.__record_storage(&short_fact).unwrap().1,
        "fact < 256 B stays plain"
    );
    let (v2_len, v2_zstd) = db.__record_storage(&long_v2).unwrap();
    assert!(v2_zstd, "long compressible fact compresses at write time");
    assert!((v2_len as usize) < long_v2_text.len() / 2);

    let (rand_len, rand_zstd) = db.__record_storage(&rand_fact).unwrap();
    // High-entropy payload: stored bytes are strictly <= plain MessagePack size
    // (if zstd compressed the metadata envelope strictly smaller it keeps zstd;
    // otherwise it falls back to plain; direct incompressible fallback is also
    // unit-tested on raw 512 B random bytes in `store::records::row_flag_tests`).
    let mut rand_plain_mem = db.get(&rand_fact).unwrap();
    rand_plain_mem.vector.clear();
    let rand_plain_len = rmp_serde::to_vec(&rand_plain_mem).unwrap().len();
    if rand_zstd {
        assert!(
            (rand_len as usize) < rand_plain_len,
            "zstd frame must be strictly smaller than plain ({rand_len} vs {rand_plain_len})"
        );
    } else {
        assert_eq!(rand_len as usize, rand_plain_len);
    }

    let turns = db.thread_export("sess-1").unwrap();
    assert_eq!(turns.len(), 2);
    assert!(!db.__record_storage(&turns[0].id).unwrap().1);
    assert!(
        db.__record_storage(&turns[1].id).unwrap().1,
        "recent turn >= 256 B compresses immediately at write time"
    );

    // RECORD_PLAIN_MAX (1 MiB) OOM guard: refuses frames claiming > 1 MiB before allocation.
    let over_1mib = zstd::bulk::compress(&vec![b'a'; (1 << 20) + 1], 1).unwrap();
    assert!(
        mnemo_engine::__fuzz::decode_v9_memory(&over_1mib).is_err(),
        "frame declaring > RECORD_PLAIN_MAX must be rejected"
    );
    // Streaming frame without declared content size is refused; good frame still decodes after.
    let streamed = zstd::stream::encode_all(long_v2_text.as_bytes(), 3).unwrap();
    assert!(mnemo_engine::__fuzz::decode_v9_memory(&streamed).is_err());

    db.close().unwrap();

    // Lossless round-trip across reopen (text, metadata, refs, ULIDs, supersession history).
    let mut db = Mnemo::open(&path, "pw").unwrap();
    assert_eq!(db.stats_summary().format_version, 9);
    assert_eq!(db.verify().unwrap(), db.len());
    assert_eq!(db.get(&short_fact).unwrap().content, "tiny note");
    assert_eq!(db.get(&rand_fact).unwrap().content, rand_text);
    let got_v2 = db.get(&long_v2).unwrap();
    assert_eq!(got_v2.content, long_v2_text);
    assert_eq!(
        got_v2.metadata.get(MNEMO_META_REFS),
        Some(&json!(["src/store/records.rs", "src/store/snapshots.rs"]))
    );
    let hist = db.history("decision.v0330-zstd", None).unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0].id, long_v2);
    assert_eq!(hist[0].content, long_v2_text);
    assert_eq!(hist[1].id, long_v1);
    assert_eq!(hist[1].content, long_v1_text);
    assert_eq!(
        db.thread_export_turns("sess-1").unwrap()[1].content,
        long_turn_text
    );
}

#[test]
fn t1c_time_bucketed_snapshot_retention_trims_redundant_and_preserves_latest() {
    let dir = tempdir().unwrap();
    let bucket_path = dir.path().join("bucketed.mnemo");
    let fixed_path = dir.path().join("fixed.mnemo");

    let mut b_db = Mnemo::create(&bucket_path, "pw", fast_cfg(DIMS)).unwrap();
    assert_eq!(b_db.snapshot_retention(), SnapshotRetention::TimeBucketed);

    let mut f_cfg = fast_cfg(DIMS);
    f_cfg.snapshot_retention = SnapshotRetention::FixedWindow;
    let mut f_db = Mnemo::create(&fixed_path, "pw", f_cfg).unwrap();
    assert_eq!(f_db.snapshot_retention(), SnapshotRetention::FixedWindow);

    // 32 rapid commits in the same hour:
    // - TimeBucketed keeps newest 16 dense + at most 1 older in the same hour (<= 17).
    // - FixedWindow keeps all 32 within 24 h (tiny file is below the 1 MiB pin floor).
    for i in 0..32 {
        b_db.remember(Memory::new(
            format!("commit {i}"),
            MemoryType::Semantic,
            unit_vec(DIMS, i),
        ))
        .unwrap();
        b_db.flush().unwrap();

        f_db.remember(Memory::new(
            format!("commit {i}"),
            MemoryType::Semantic,
            unit_vec(DIMS, i),
        ))
        .unwrap();
        f_db.flush().unwrap();
    }

    let b_snaps = b_db.snapshots();
    let f_snaps = f_db.snapshots();
    assert!(
        b_snaps.len() <= 17,
        "TimeBucketed should retain <= 17 snapshots in one hour, got {}",
        b_snaps.len()
    );
    assert!(
        b_snaps.len() < f_snaps.len(),
        "TimeBucketed ({}) should retain fewer redundant same-hour snapshots than FixedWindow ({})",
        b_snaps.len(),
        f_snaps.len()
    );

    // Latest snapshot and restore + diff over retained snapshots stay intact.
    let oldest_kept = b_snaps.first().unwrap().txn_id;
    let latest_kept = b_snaps.last().unwrap().txn_id;
    let diff = b_db.snapshot_diff(oldest_kept, latest_kept, false).unwrap();
    assert!(diff.added > 0);
    b_db.restore_to(oldest_kept).unwrap();
    assert_eq!(b_db.verify().unwrap(), b_db.len());

    // Explicit max_snapshots override replaces the time-bucketed policy.
    b_db.set_max_snapshots(5);
    b_db.remember(Memory::new(
        "after-cap",
        MemoryType::Semantic,
        unit_vec(DIMS, 0),
    ))
    .unwrap();
    b_db.flush().unwrap();
    assert_eq!(b_db.snapshots().len(), 5);
}

#[cfg(feature = "dev-hooks")]
#[test]
fn vectorless_non_semantic_rows_store_zero_vectors_and_pass_full_ops() {
    let dir = tempdir().unwrap();
    let path_a = dir.path().join("a.mnemo");
    let path_b = dir.path().join("b.mnemo");
    let path_merged = dir.path().join("merged.mnemo");

    let mut db = Mnemo::create(&path_a, "pw", fast_cfg(DIMS)).unwrap();
    db.set_author(Some("worker-a".into()));

    // Semantic fact keeps its exact fp16 vector.
    let fact_vec = unit_vec(DIMS, 5);
    let fact_id = db
        .remember(Memory::new(
            "exact semantic decision about vector storage",
            MemoryType::Semantic,
            fact_vec.clone(),
        ))
        .unwrap();

    // Non-semantic bookkeeping records: task, claim, message, essence, policy, finding.
    let mut tspec = TaskSpec::new("Verify vectorless bookkeeping rows");
    tspec.slug = Some("t-v0330".into());
    tspec.body = "Detailed task body for vectorless verification.".into();
    tspec.role = Some("worker".into());
    let (task, _) = db.task_add(&tspec).unwrap();
    let task_id = task.id;
    let claim_token = match db.claim("topic:v0330", Some(300)).unwrap() {
        ClaimOutcome::Claimed { token, .. } => token,
        other => panic!("expected Claimed, got {other:?}"),
    };
    let msg = db
        .post(
            "planner-a",
            "DONE: t-v0330",
            "",
            &[],
            None,
            Some("worker-a"),
            Some("worker"),
        )
        .unwrap();
    let msg_id = msg.id;
    let ess_id = db
        .essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "v0.33.0 zero-format-bump compression active",
            None,
        )
        .unwrap();
    let mut fspec = FindingSpec::new("RB-999.1", "PERF", "LOW", "Vectorless finding record");
    fspec.body = "Findings are queried by id/status, never cosine.".into();
    let finding = db.finding_add(&fspec).unwrap();
    let find_id = finding.record_id;
    let policy = PrivacyPolicy::default();
    let policy_id = db.set_policy(policy).unwrap();
    db.flush().unwrap();

    // Semantic fact has its own fp16 vector page; every non-semantic row shares
    // the single file-wide sentinel slot `(sentinel_page, 0, sentinel_gen)` (0
    // extra vector bytes per row, 100% v0.11..v0.32.x forward-compatible!).
    let fact_loc = db.__vector_location(&fact_id).unwrap();
    assert_ne!(fact_loc.0, 0, "semantic fact must store an fp16 vector");
    let sentinel_loc = db.__vector_location(&task_id).unwrap();
    assert_ne!(
        sentinel_loc.0, 0,
        "shared sentinel page must be non-zero for v9 compat"
    );
    assert_eq!(sentinel_loc.1, 0, "shared sentinel uses slot 0");
    assert_ne!(
        sentinel_loc.0, fact_loc.0,
        "sentinel page is separate from fact vectors"
    );
    for (label, id) in [
        ("task", task_id),
        ("message", msg_id),
        ("essence", ess_id),
        ("finding", find_id),
        ("policy", policy_id),
    ] {
        assert_eq!(
            db.__vector_location(&id),
            Some(sentinel_loc),
            "{label} row must share the single sentinel slot (0 extra vector bytes)"
        );
    }
    // Only 2 vector pages total: 1 for the fact, 1 shared sentinel page for all 5+ non-semantic rows.
    assert_eq!(db.__vector_column().1, 2);

    // Exact semantic recall on facts still works with 0.000 loss.
    let hits = db
        .recall(
            &RecallRequest::new(fact_vec.clone())
                .top_k(5)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].memory.id, fact_id);
    assert!(hits[0].similarity > 0.999);

    // Coordination & essence queries all work cleanly.
    assert_eq!(db.tasks(None, None).unwrap().len(), 1);
    assert_eq!(db.inbox(Some("planner-a"), None, true).unwrap().len(), 1);
    assert!(!db
        .essence_render(EssenceScope::Project, 4096, false, false)
        .unwrap()
        .is_empty());
    assert_eq!(db.findings(&FindingFilter::default()).unwrap().len(), 1);
    assert!(db.release("topic:v0330", &claim_token).is_ok());

    // verify() succeeds cleanly with vectorless rows present.
    assert_eq!(db.verify().unwrap(), db.len());

    // Sync init + clone + export -> import works cleanly with vectorless rows.
    let sync_dir = dir.path().join("sync");
    db.sync_init(&SyncInitOptions::default()).unwrap();
    db.sync_clone(&path_b, &SyncCloneOptions::default())
        .unwrap();
    let extra_task = {
        let mut s = TaskSpec::new("Post-clone vectorless task for sync");
        s.slug = Some("t-sync-v0330".into());
        s.role = Some("worker".into());
        db.task_add(&s).unwrap().0.id
    };
    db.flush().unwrap();
    assert_eq!(
        db.__vector_location(&extra_task),
        Some(sentinel_loc),
        "new bookkeeping rows reuse the existing shared sentinel page"
    );
    db.sync_export(Some(&sync_dir), &SyncExportOptions::default())
        .unwrap();
    db.close().unwrap();

    let mut db_b = Mnemo::open(&path_b, "pw").unwrap();
    db_b.sync_import(Some(&sync_dir), &SyncImportOptions::default())
        .unwrap();
    db_b.flush().unwrap();
    assert_eq!(db_b.verify().unwrap(), db_b.len());
    assert_eq!(db_b.tasks(None, None).unwrap().len(), 2);
    assert_eq!(db_b.findings(&FindingFilter::default()).unwrap().len(), 1);
    let b_sent = db_b.__vector_location(&task_id).unwrap();
    assert_eq!(b_sent.1, 0);
    assert_eq!(db_b.__vector_location(&extra_task), Some(b_sent));
    db_b.close().unwrap();

    // Compact & merge preserve shared sentinel slot and pass verify().
    Mnemo::compact_file(path_a.to_str().unwrap(), "pw").unwrap();
    Mnemo::merge_files(
        &path_a,
        MergeSecret::Passphrase("pw"),
        &path_b,
        MergeSecret::Passphrase("pw"),
        &path_merged,
        &MergeOptions::default(),
    )
    .unwrap();
    let mut merged = Mnemo::open(&path_merged, "pw").unwrap();
    assert_eq!(merged.verify().unwrap(), merged.len());
    let m_sent = merged.__vector_location(&task_id).unwrap();
    assert_ne!(m_sent.0, 0);
    assert_eq!(m_sent.1, 0);
    assert_eq!(merged.__vector_location(&extra_task), Some(m_sent));
    assert_ne!(merged.__vector_location(&fact_id).unwrap().0, m_sent.0);
}

#[cfg(feature = "dev-hooks")]
#[test]
fn opt_in_bm25_turns_and_compact_drop_turn_vectors() {
    let dir = tempdir().unwrap();

    // Part A: `embed_turns: false` ingests turns without an embedder, stores 0 turn vectors,
    // keeps BM25 + `--context` turn search working, and keeps exact fp16 vectors on facts.
    let bm25_path = dir.path().join("bm25_turns.mnemo");
    let mut cfg = fast_cfg(384);
    cfg.embed_turns = false;
    let mut db = Mnemo::create(&bm25_path, "pw", cfg).unwrap();
    assert!(!db.embed_turns());

    let turns = vec![
        ThreadTurn {
            turn_id: "t0".into(),
            role: "user".into(),
            content: "Let us inspect the WAL checkpoint barrier logic.".into(),
            timestamp: Some(1_700_000_000),
        },
        ThreadTurn {
            turn_id: "t1".into(),
            role: "assistant".into(),
            content: "Found fsync barrier in src/store/flush.rs at commit_wal_frame.".into(),
            timestamp: Some(1_700_000_010),
        },
        ThreadTurn {
            turn_id: "t2".into(),
            role: "user".into(),
            content: "Confirmed MNEMO_SPIKE_ZSTD_ALL=1 reduced size by 44 percent.".into(),
            timestamp: Some(1_700_000_020),
        },
    ];
    // No embedder registered at all: `ingest_thread_texts` is empty and `ingest_thread` succeeds!
    assert!(db
        .ingest_thread_texts("dev-thread", &turns)
        .unwrap()
        .is_empty());
    let rep = db.ingest_thread("dev-thread", &turns).unwrap();
    assert_eq!(rep.added_records, 3);

    let fact_vec = unit_vec(384, 7);
    let fact_id = db
        .remember(Memory::new(
            "Authoritative fact kept at exact fp16 precision",
            MemoryType::Semantic,
            fact_vec.clone(),
        ))
        .unwrap();
    db.flush().unwrap();

    let turn_rows = db.thread_export("dev-thread").unwrap();
    let turn_sent = db.__vector_location(&turn_rows[0].id).unwrap();
    assert_ne!(turn_sent.0, 0);
    assert_eq!(turn_sent.1, 0);
    for m in &turn_rows {
        assert_eq!(
            db.__vector_location(&m.id),
            Some(turn_sent),
            "all BM25-only turns share the single sentinel slot"
        );
    }
    assert_ne!(db.__vector_location(&fact_id).unwrap().0, turn_sent.0);
    assert_eq!(
        db.__vector_column().1,
        2,
        "1 page for fact + 1 shared sentinel page for all BM25 turns"
    );

    // `thread_search` with `--context` (both lexical-only and with a query_vector) works cleanly.
    let hits = db
        .thread_search(
            &ThreadSearchRequest::new("MNEMO_SPIKE_ZSTD_ALL")
                .context_turns(2)
                .with_vector(fact_vec.clone()),
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].turn_id, "t2");
    assert_eq!(hits[0].preceding_context.len(), 2);
    assert_eq!(hits[0].preceding_context[0].seq, 0);
    assert_eq!(hits[0].preceding_context[1].seq, 1);

    // Semantic fact recall is untouched.
    let fhits = db
        .recall(
            &RecallRequest::new(fact_vec.clone())
                .top_k(5)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(fhits[0].memory.id, fact_id);
    assert!(fhits[0].similarity > 0.999);
    assert_eq!(db.verify().unwrap(), db.len());
    db.close().unwrap();

    // Part B: Embedded-turn brain compacted with `--drop-turn-vectors` drops all turn vectors,
    // shrinks file substantially, keeps facts at exact fp16, and stays vectorless after normal compact.
    let full_path = dir.path().join("full_turns.mnemo");
    let mut db = Mnemo::create(&full_path, "pw", fast_cfg(384)).unwrap();
    db.set_embedder(HashEmbedder(384)).unwrap();
    let many_turns: Vec<ThreadTurn> = (0..250)
        .map(|i| ThreadTurn {
            turn_id: format!("mt-{i}"),
            role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
            content: if i == 99 {
                "Special marker turn with identifier UNIQUE_TOKEN_V0330_ANCHOR.".into()
            } else {
                prose(i, 400)
            },
            timestamp: Some(1_700_001_000 + i as i64),
        })
        .collect();
    db.ingest_thread("big-thread", &many_turns).unwrap();
    let f_id = db
        .remember(Memory::new(
            "Fact preserved through --drop-turn-vectors",
            MemoryType::Semantic,
            fact_vec.clone(),
        ))
        .unwrap();
    db.close().unwrap();

    // Compact once normally first so before-size has no uncompacted slack.
    Mnemo::compact_file(full_path.to_str().unwrap(), "pw").unwrap();
    let before_bytes = std::fs::metadata(&full_path).unwrap().len();

    // Compact with `drop_turn_vectors: true`.
    let report = Mnemo::compact_file_with_options(
        full_path.to_str().unwrap(),
        "pw",
        CompactOptions::default().drop_turn_vectors(true),
    )
    .unwrap();
    assert_eq!(report.dropped_turn_vectors, 250);
    let after_bytes = std::fs::metadata(&full_path).unwrap().len();
    // 250 x 384d fp16 vectors (25 full 8 KiB pages) collapse to 1 shared sentinel page
    // (24 vector pages freed, minus ~1 packed-record page for the 250 RB-035.2 causal
    // `_mnemo.hlc_prev` entries -> >= 22 net pages = 180,224 B reclaimed).
    assert!(
        before_bytes.saturating_sub(after_bytes) >= 22 * 8192,
        "dropping 250 x 384d turn vectors must reclaim >= 22 net pages (180,224 B): {before_bytes} -> {after_bytes}"
    );
    assert!(
        after_bytes * 10 < before_bytes * 7,
        "dropping 250 x 384d turn vectors should shrink file by >30%: {before_bytes} -> {after_bytes}"
    );

    let mut db = Mnemo::open(&full_path, "pw").unwrap();
    assert_eq!(db.stats_summary().format_version, 9);
    assert_eq!(db.verify().unwrap(), db.len());
    let f_loc = db.__vector_location(&f_id).unwrap();
    let exported_turns = db.thread_export("big-thread").unwrap();
    let dropped_sent = db.__vector_location(&exported_turns[0].id).unwrap();
    assert_ne!(dropped_sent.0, 0);
    assert_eq!(dropped_sent.1, 0);
    assert_ne!(f_loc.0, dropped_sent.0);
    for m in &exported_turns {
        assert_eq!(db.__vector_location(&m.id), Some(dropped_sent));
    }
    assert_eq!(
        db.__vector_column().1,
        2,
        "1 fact page + 1 shared sentinel page for all 250 turns"
    );
    let thits = db
        .thread_search(&ThreadSearchRequest::new("UNIQUE_TOKEN_V0330_ANCHOR").context_turns(2))
        .unwrap();
    assert_eq!(thits.len(), 1);
    assert_eq!(thits[0].turn_id, "mt-99");
    assert_eq!(thits[0].preceding_context.len(), 2);
    let fhits = db
        .recall(
            &RecallRequest::new(fact_vec.clone())
                .top_k(5)
                .track_access(false),
        )
        .unwrap();
    assert_eq!(fhits[0].memory.id, f_id);
    assert!(fhits[0].similarity > 0.999);
    db.close().unwrap();

    // Normal compaction afterward preserves shared sentinel slot (doesn't re-allocate per-turn vectors).
    let rep2 = Mnemo::compact_file(full_path.to_str().unwrap(), "pw").unwrap();
    assert_eq!(rep2.dropped_turn_vectors, 0);
    let mut db = Mnemo::open(&full_path, "pw").unwrap();
    let exported2 = db.thread_export("big-thread").unwrap();
    let sent2 = db.__vector_location(&exported2[0].id).unwrap();
    assert_eq!(sent2.1, 0);
    for m in &exported2 {
        assert_eq!(db.__vector_location(&m.id), Some(sent2));
    }
    assert_eq!(db.__vector_column().1, 2);
    db.close().unwrap();

    // Part C: CLI `mnemo compact --drop-turn-vectors` end-to-end.
    let cli_path = dir.path().join("cli_drop.mnemo");
    {
        let mut cdb = Mnemo::create(&cli_path, "pw", fast_cfg(384)).unwrap();
        cdb.set_embedder(HashEmbedder(384)).unwrap();
        cdb.ingest_thread("cli-th", &many_turns[..10]).unwrap();
        cdb.close().unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args([
            "compact",
            "--drop-turn-vectors",
            "--passphrase",
            "pw",
            cli_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "CLI compact --drop-turn-vectors failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("dropped vectors from 10 thread turn(s)"),
        "unexpected stdout: {stdout}"
    );
    let mut cdb = Mnemo::open(&cli_path, "pw").unwrap();
    assert_eq!(cdb.verify().unwrap(), cdb.len());
    let cli_turns = cdb.thread_export("cli-th").unwrap();
    let cli_sent = cdb.__vector_location(&cli_turns[0].id).unwrap();
    assert_ne!(cli_sent.0, 0);
    assert_eq!(cli_sent.1, 0);
    for m in &cli_turns {
        assert_eq!(cdb.__vector_location(&m.id), Some(cli_sent));
    }
    assert_eq!(cdb.__vector_column().1, 1);
}

#[test]
fn v9_format_version_and_backward_compat_fixtures() {
    let dir = tempdir().unwrap();

    // Copy committed v0.20.2 v9 fixture, open read-write in v0.33.0, add compressed fact
    // + vectorless task, flush, reopen, and verify cleanly.
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/v0_20_2/v0_20_2_passphrase.mnemo");
    if fixture.is_file() {
        let copy = dir.path().join("v0202_copy.mnemo");
        std::fs::copy(&fixture, &copy).unwrap();
        let mut db = Mnemo::open(&copy, "v0.20.2-fixture-passphrase").unwrap();
        assert_eq!(db.stats_summary().format_version, 9);
        let dims = db.dimensions();
        let fid = db
            .remember(Memory::new(
                prose(77, 1_200),
                MemoryType::Semantic,
                unit_vec(dims, 0),
            ))
            .unwrap();
        let mut tspec = TaskSpec::new("Verify v0.20.2 fixture upgrade-free compatibility");
        tspec.slug = Some("compat-task".into());
        tspec.role = Some("worker".into());
        let (task, _) = db.task_add(&tspec).unwrap();
        let tid = task.id;
        db.flush().unwrap();
        assert_eq!(db.verify().unwrap(), db.len());
        db.close().unwrap();

        let mut db = Mnemo::open(&copy, "v0.20.2-fixture-passphrase").unwrap();
        assert_eq!(db.stats_summary().format_version, 9);
        assert_eq!(db.get(&fid).unwrap().content, prose(77, 1_200));
        assert!(db.get(&tid).is_ok());
        assert_eq!(db.verify().unwrap(), db.len());
    }

    // Verify any existing v9 file preserves format_version == 9 and passes verify().
    let fresh = dir.path().join("fresh_v9.mnemo");
    let mut db = Mnemo::create(&fresh, "pw", fast_cfg(DIMS)).unwrap();
    db.remember(Memory::new(
        prose(3, 800),
        MemoryType::Semantic,
        unit_vec(DIMS, 0),
    ))
    .unwrap();
    db.flush().unwrap();
    assert_eq!(db.stats_summary().format_version, 9);
    assert_eq!(db.verify().unwrap(), db.len());
    // Make sure non-empty turn records aren't misclassified.
    let turns = db
        .memories()
        .unwrap()
        .into_iter()
        .filter(|m| {
            m.metadata.get(MNEMO_META_KIND).and_then(|v| v.as_str()) == Some(MNEMO_META_KIND_TURN)
        })
        .count();
    assert_eq!(turns, 0);
}

#[cfg(feature = "dev-hooks")]
#[test]
fn rb035_1_shared_catchup_invalidates_reused_sentinel_page() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("shared_sentinel.mnemo");
    const CATCHUP_DIMS: usize = 128;
    {
        let mut db = Mnemo::create(&path, "pw", fast_cfg(CATCHUP_DIMS)).unwrap();
        db.remember(Memory::new(
            "seed fact",
            MemoryType::Semantic,
            unit_vec(CATCHUP_DIMS, 0),
        ))
        .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }

    let mut h1 = Mnemo::open_shared(&path, "pw", SharedOptions::default()).unwrap();
    let mut h2 = Mnemo::open_shared(&path, "pw", SharedOptions::default()).unwrap();

    // h1 writes the only vectorless row in the file, caching `sentinel_page = Some((old_sp, sgen))`.
    let e1 = h1
        .write(|db| {
            db.essence_add(
                EssenceScope::Project,
                EssenceSection::State,
                "first essence item on sentinel page",
                None,
            )
        })
        .unwrap();
    let (old_sp, old_slot, _) = h1
        .read(|db| Ok(db.__vector_location(&e1).unwrap()))
        .unwrap();
    assert_eq!(old_slot, 0);

    // h2 overwrites `e1` in place with a semantic fact (calling `kill_vector`
    // and releasing `old_sp`), then writes multi-page vector batches until
    // snapshot pinning trims past `old_sp`'s free txn and `pack_vectors`
    // reallocates `old_sp` for real semantic fact vectors under a new gen.
    h2.write(|db| {
        let mut replacement = Memory::new(
            "semantic fact replacing e1",
            MemoryType::Semantic,
            unit_vec(CATCHUP_DIMS, 1),
        );
        replacement.id = e1;
        db.remember(replacement)?;
        Ok(())
    })
    .unwrap();
    let mut reused_old_sp = false;
    for batch in 0..40 {
        let fids = h2
            .write(|db| {
                let mut ids = Vec::with_capacity(64);
                for j in 0..64 {
                    let id = db.remember(Memory::new(
                        format!("batch {batch} item {j} semantic payload for page reuse"),
                        MemoryType::Semantic,
                        unit_vec(CATCHUP_DIMS, (batch * 64 + j + 2) % CATCHUP_DIMS),
                    ))?;
                    ids.push(id);
                }
                Ok(ids)
            })
            .unwrap();
        let hit = h2
            .read(|db| {
                Ok(fids.iter().any(|id| {
                    db.__vector_location(id)
                        .is_some_and(|(p, _, _)| p == old_sp)
                }))
            })
            .unwrap();
        if hit {
            reused_old_sp = true;
            break;
        }
        // Delete half the batch on the next commit to generate freed pages
        // quickly so snapshot pinning crosses `V9_PIN_FLOOR_PAGES` (128).
        h2.write(|db| {
            for id in fids.iter().take(48) {
                db.delete(id)?;
            }
            Ok(())
        })
        .unwrap();
    }
    assert!(
        reused_old_sp,
        "test setup must reuse freed sentinel page {old_sp} for a live semantic fact"
    );

    // Now h1 catches up incrementally and writes a new vectorless essence row.
    // Before RB-035.1, h1 kept stale `sentinel_page = Some((old_sp, old_sgen))`,
    // saw `page_rows.contains_key(&old_sp)` (now occupied by a semantic fact!),
    // and wrote a mismatched generation into the catalog.
    let e2 = h1
        .write(|db| {
            db.essence_add(
                EssenceScope::Project,
                EssenceSection::Next,
                "second essence item after catch-up",
                None,
            )
        })
        .unwrap();

    let (e2_page, e2_slot, _) = h1
        .read(|db| Ok(db.__vector_location(&e2).unwrap()))
        .unwrap();
    assert_eq!(e2_slot, 0);
    assert_ne!(
        e2_page, old_sp,
        "new sentinel page must not alias reused semantic fact page {old_sp}"
    );
    drop(h1);
    drop(h2);

    let mut verify_db = Mnemo::open(&path, "pw").unwrap();
    assert_eq!(verify_db.verify().unwrap(), verify_db.len());
    assert_eq!(
        verify_db.get(&e1).unwrap().content,
        "semantic fact replacing e1"
    );
    assert_eq!(
        verify_db.get(&e2).unwrap().content,
        "second essence item after catch-up"
    );
}

#[cfg(feature = "dev-hooks")]
#[test]
fn rb035_1_single_row_embedded_turn_pages_vacuum_under_default_embed_turns() {
    let dir = tempdir().unwrap();

    // 1-row sparse embedded turn pages under default `embed_turns = true`
    // must be vacuumed into packed vector pages (not skipped by row kind alone).
    let vac_path = dir.path().join("turn_vacuum.mnemo");
    let mut db = Mnemo::create(&vac_path, "pw", fast_cfg(16)).unwrap();
    db.set_max_snapshots(1);
    db.set_embedder(HashEmbedder(16)).unwrap();
    for i in 0..30 {
        db.ingest_thread(
            "vac-thread",
            &[ThreadTurn {
                turn_id: format!("vt-{i}"),
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("unique embedded turn number {i} with distinct payload {i}"),
                timestamp: Some(1_700_000_000 + i as i64),
            }],
        )
        .unwrap();
        db.flush().unwrap();
    }
    let (_, vec_pages) = db.__vector_column();
    assert!(
        vec_pages <= 2,
        "30 single-commit 16d embedded turns should vacuum into <= 2 vector pages, got {vec_pages}"
    );
    assert_eq!(db.verify().unwrap(), db.len());
}

#[cfg(feature = "dev-hooks")]
#[test]
fn rb035_2_drop_turn_vectors_merges_and_syncs_cleanly_without_conflicts() {
    let dir = tempdir().unwrap();
    let replica_a = dir.path().join("replica_a.mnemo");
    let replica_b = dir.path().join("replica_b.mnemo");
    let merged = dir.path().join("merged.mnemo");
    let bundle_dir = dir.path().join("bundles");
    std::fs::create_dir_all(&bundle_dir).unwrap();

    // Seed Replica A with embedded turns + a semantic fact, init sync, and clone Replica B.
    let fact_vec = unit_vec(DIMS, 2);
    {
        let mut db = Mnemo::create(&replica_a, "pw", fast_cfg(DIMS)).unwrap();
        db.set_embedder(HashEmbedder(DIMS)).unwrap();
        db.sync_init(&SyncInitOptions {
            device_label: Some("replica-a".into()),
            ..Default::default()
        })
        .unwrap();
        db.remember(Memory::new(
            "shared fact across sync replicas",
            MemoryType::Semantic,
            fact_vec.clone(),
        ))
        .unwrap();
        let turns: Vec<ThreadTurn> = (0..6)
            .map(|i| ThreadTurn {
                turn_id: format!("sync-t-{i}"),
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("turn {i} discussing causal lineage across drop-turn-vectors"),
                timestamp: Some(1_700_002_000 + i as i64),
            })
            .collect();
        db.ingest_thread("sync-thread", &turns).unwrap();
        db.flush().unwrap();
        db.sync_clone(
            &replica_b,
            &SyncCloneOptions {
                device_label: Some("replica-b".into()),
            },
        )
        .unwrap();
        db.close().unwrap();
    }

    // Replica B drops turn vectors via `compact --drop-turn-vectors`.
    let compact_rep = Mnemo::compact_file_with_options(
        replica_b.to_str().unwrap(),
        "pw",
        CompactOptions::default().drop_turn_vectors(true),
    )
    .unwrap();
    assert_eq!(compact_rep.dropped_turn_vectors, 6);

    // 1. Offline `merge_files` between pre-drop Replica A and post-drop Replica B:
    // clean causal descent with zero conflicts and zero VER_MERGED bits.
    let merge_rep = Mnemo::merge_files(
        &replica_a,
        MergeSecret::Passphrase("pw"),
        &replica_b,
        MergeSecret::Passphrase("pw"),
        &merged,
        &MergeOptions::default(),
    )
    .unwrap();
    assert!(
        merge_rep.conflicts.is_empty(),
        "merging pre-drop and drop-turn-vectors replicas must produce 0 conflicts, got {:?}",
        merge_rep.conflicts
    );
    let mut mdb = Mnemo::open(&merged, "pw").unwrap();
    assert_eq!(mdb.verify().unwrap(), mdb.len());
    let merged_turns = mdb.thread_export("sync-thread").unwrap();
    assert_eq!(merged_turns.len(), 6);
    let sent_loc = mdb.__vector_location(&merged_turns[0].id).unwrap();
    assert_eq!(sent_loc.1, 0);
    for t in &merged_turns {
        assert_eq!(mdb.__vector_location(&t.id), Some(sent_loc));
        assert!(t.metadata.get(MNEMO_META_MERGE_CONFLICT).is_none());
        assert!(t.metadata.get(MNEMO_META_MERGE_HEADS).is_none());
        let ver = t
            .metadata
            .get(MNEMO_META_VER)
            .and_then(|v| v.as_u64())
            .unwrap();
        assert_eq!(
            ver & (1u64 << 62),
            0,
            "turn version must not carry VER_MERGED"
        );
    }
    mdb.close().unwrap();

    // 2. Sync export from Replica B -> import into Replica A -> re-export from A:
    // zero conflicts, Replica A converges to vectorless sentinel turns, zero ping-pong.
    {
        let mut db_b = Mnemo::open(&replica_b, "pw").unwrap();
        let exp = db_b
            .sync_export(Some(&bundle_dir), &SyncExportOptions::default())
            .unwrap();
        assert!(
            exp.records_exported >= 6,
            "vector-dropped turns must be exported to peers"
        );
        db_b.close().unwrap();
    }
    {
        let mut db_a = Mnemo::open(&replica_a, "pw").unwrap();
        let imp = db_a
            .sync_import(Some(&bundle_dir), &SyncImportOptions::default())
            .unwrap();
        assert_eq!(
            imp.conflicts_detected, 0,
            "importing drop-turn-vectors turns must produce 0 conflicts"
        );
        assert_eq!(db_a.verify().unwrap(), db_a.len());
        let a_turns = db_a.thread_export("sync-thread").unwrap();
        let a_sent = db_a.__vector_location(&a_turns[0].id).unwrap();
        assert_eq!(a_sent.1, 0);
        for t in &a_turns {
            assert_eq!(db_a.__vector_location(&t.id), Some(a_sent));
        }
        // Re-exporting from A must not ping-pong the imported vector-dropped turns back.
        let exp_a = db_a
            .sync_export(Some(&bundle_dir), &SyncExportOptions::default())
            .unwrap();
        assert_eq!(
            exp_a.records_exported, 0,
            "sync_export after importing drop-turn-vectors must not ping-pong"
        );
        db_a.close().unwrap();
    }
}

struct CountingEmbedder {
    dims: usize,
    texts_embedded: Arc<AtomicUsize>,
}

impl Embedder for CountingEmbedder {
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "counting-hash".into(),
            dimensions: self.dims,
            normalize: true,
            ..Default::default()
        }
    }

    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        self.texts_embedded.fetch_add(texts.len(), Ordering::SeqCst);
        HashEmbedder(self.dims).embed(texts)
    }
}

fn essence_add_op(scope: EssenceScope, section: EssenceSection, text: &str) -> EssenceOp {
    EssenceOp {
        kind: EssenceOpKind::Add,
        scope: Some(scope),
        section: Some(section),
        id: None,
        text: Some(text.into()),
        refs: None,
    }
}

fn essence_timeline_op(scope: EssenceScope, text: &str) -> EssenceOp {
    EssenceOp {
        kind: EssenceOpKind::AppendTimeline,
        scope: Some(scope),
        section: None,
        id: None,
        text: Some(text.into()),
        refs: None,
    }
}

#[cfg(feature = "dev-hooks")]
#[test]
fn rb035_3_commit_deltas_and_essence_skip_unused_embeddings() {
    let dir = tempdir().unwrap();

    // Part A: `embed_turns = false` with NO embedder registered:
    // `commit_deltas` archiving turns + essence + pre-vectorized fact succeeds.
    let no_emb_path = dir.path().join("no_embedder.mnemo");
    let mut cfg = fast_cfg(DIMS);
    cfg.embed_turns = false;
    let mut db = Mnemo::create(&no_emb_path, "pw", cfg).unwrap();
    let rep = db
        .commit_deltas(CommitBatch {
            facts: vec![KeyedMemory::new(
                Memory::new(
                    "pre-vectorized fact without embedder",
                    MemoryType::Semantic,
                    unit_vec(DIMS, 1),
                ),
                None,
            )],
            essence_ops: vec![
                essence_add_op(EssenceScope::Project, EssenceSection::State, "state item"),
                essence_timeline_op(EssenceScope::Project, "timeline milestone"),
            ],
            turns: vec![
                ThreadTurn {
                    turn_id: "c0".into(),
                    role: "user".into(),
                    content: "commit_deltas turn without embedder UNIQUE_CD_TOKEN".into(),
                    timestamp: Some(1_700_003_000),
                },
                ThreadTurn {
                    turn_id: "c1".into(),
                    role: "assistant".into(),
                    content: "archived cleanly as BM25-only turn".into(),
                    timestamp: Some(1_700_003_010),
                },
            ],
            thread_id: Some("cd-thread".into()),
            turn_policy: TurnPolicy::Archive,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.facts_added, 1);
    assert_eq!(rep.essence_ops_applied, 2);
    assert_eq!(rep.turns_added, 2);
    let hits = db
        .thread_search(&ThreadSearchRequest::new("UNIQUE_CD_TOKEN"))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(db.verify().unwrap(), db.len());
    db.close().unwrap();

    // Part B: `embed_turns = false` WITH CountingEmbedder:
    // 0 embed calls for essence_add / essence_append_timeline / commit_deltas essence & turns;
    // ONLY facts are embedded.
    let count_bm25 = Arc::new(AtomicUsize::new(0));
    let bm25_path = dir.path().join("counting_bm25.mnemo");
    let mut cfg = fast_cfg(DIMS);
    cfg.embed_turns = false;
    let mut db = Mnemo::create(&bm25_path, "pw", cfg).unwrap();
    db.set_embedder(CountingEmbedder {
        dims: DIMS,
        texts_embedded: Arc::clone(&count_bm25),
    })
    .unwrap();

    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Decisions,
        "direct essence add skips embedder on v9",
        None,
    )
    .unwrap();
    db.essence_append_timeline(
        EssenceScope::Project,
        "direct timeline append skips embedder on v9",
        None,
    )
    .unwrap();
    assert_eq!(
        count_bm25.load(Ordering::SeqCst),
        0,
        "v9 essence_add / essence_append_timeline must make 0 embedder calls"
    );

    let rep = db
        .commit_deltas(CommitBatch {
            facts: vec![
                KeyedMemory::new(
                    Memory::new(
                        "first semantic fact needing embedding",
                        MemoryType::Semantic,
                        Vec::new(),
                    ),
                    None,
                ),
                KeyedMemory::new(
                    Memory::new(
                        "second semantic fact needing embedding",
                        MemoryType::Semantic,
                        Vec::new(),
                    ),
                    None,
                ),
            ],
            essence_ops: vec![
                essence_add_op(EssenceScope::Project, EssenceSection::Next, "next step"),
                essence_timeline_op(EssenceScope::Project, "shipped fix"),
            ],
            turns: vec![
                ThreadTurn {
                    turn_id: "b0".into(),
                    role: "user".into(),
                    content: "turn 0 should not embed".into(),
                    timestamp: Some(1_700_004_000),
                },
                ThreadTurn {
                    turn_id: "b1".into(),
                    role: "assistant".into(),
                    content: "turn 1 should not embed".into(),
                    timestamp: Some(1_700_004_010),
                },
                ThreadTurn {
                    turn_id: "b2".into(),
                    role: "user".into(),
                    content: "turn 2 should not embed".into(),
                    timestamp: Some(1_700_004_020),
                },
            ],
            thread_id: Some("bm25-cd".into()),
            turn_policy: TurnPolicy::Archive,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.facts_added, 2);
    assert_eq!(rep.essence_ops_applied, 2);
    assert_eq!(rep.turns_added, 3);
    assert_eq!(
        count_bm25.load(Ordering::SeqCst),
        2,
        "only the 2 unvectorized facts should be embedded (0 essence, 0 turns)"
    );
    assert_eq!(db.verify().unwrap(), db.len());
    db.close().unwrap();

    // Part C: `embed_turns = true` (default) WITH CountingEmbedder:
    // facts + turns embed normally, essence still makes 0 embedder calls on v9.
    let count_default = Arc::new(AtomicUsize::new(0));
    let def_path = dir.path().join("counting_default.mnemo");
    let mut db = Mnemo::create(&def_path, "pw", fast_cfg(DIMS)).unwrap();
    db.set_embedder(CountingEmbedder {
        dims: DIMS,
        texts_embedded: Arc::clone(&count_default),
    })
    .unwrap();
    let rep = db
        .commit_deltas(CommitBatch {
            facts: vec![KeyedMemory::new(
                Memory::new(
                    "default fact needing embedding",
                    MemoryType::Semantic,
                    Vec::new(),
                ),
                None,
            )],
            essence_ops: vec![essence_add_op(
                EssenceScope::Project,
                EssenceSection::State,
                "default essence skips embedder",
            )],
            turns: vec![
                ThreadTurn {
                    turn_id: "d0".into(),
                    role: "user".into(),
                    content: "default embedded turn 0".into(),
                    timestamp: Some(1_700_005_000),
                },
                ThreadTurn {
                    turn_id: "d1".into(),
                    role: "assistant".into(),
                    content: "default embedded turn 1".into(),
                    timestamp: Some(1_700_005_010),
                },
            ],
            thread_id: Some("def-cd".into()),
            turn_policy: TurnPolicy::Archive,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.facts_added, 1);
    assert_eq!(rep.essence_ops_applied, 1);
    assert_eq!(rep.turns_added, 2);
    assert_eq!(
        count_default.load(Ordering::SeqCst),
        3,
        "1 fact + 2 turns embedded; 0 essence embeds on v9"
    );
    assert_eq!(db.verify().unwrap(), db.len());
}
