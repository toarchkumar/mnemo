//! v0.24.0 (`v0240-2`): integration tests for:
//! 1. L1/L2 thread foraging primitives (`thread_list`, `thread_search` keeping
//!    fact BM25 IDF/scores 100% untouched, ranged `thread_read`) across Rust
//!    (`Mnemo` & `SharedMnemo`), CLI, and MCP.
//! 2. Zero-API-key 4-phase `mnemo consolidate --candidates` (text & JSON,
//!    strictly read-only zero `wal_seq` bump) and MCP `prompts/list` +
//!    `prompts/get` for `consolidate`.
//! 3. Privacy-safe `Mnemo::snapshot_diff` / `mnemo snapshots diff <TXN_A> <TXN_B>`
//!    (added/modified/superseded/deleted accuracy, private record bodies
//!    strictly omitted by default and shown with `--include-private`, strictly
//!    read-only).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    ConsolidateOptions, EssenceScope, EssenceSection, KdfParams, Memory, MemoryPatch, MemoryType,
    Mnemo, MnemoConfig, RecallRequest, SharedOptions, SnapshotDiffKind, ThreadSearchRequest,
    ThreadTurn, MNEMO_META_SOURCE_THREAD, MNEMO_META_SOURCE_TURNS, MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};

const PW: &str = "v0240-foraging-consolidate-diff-pw";

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn cfg() -> MnemoConfig {
    MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn mnemo_cmd(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .current_dir(cwd)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("NO_COLOR", "1")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn mnemo")
}

// ---------------------------------------------------------------------------
// 1. L1/L2 thread foraging: thread_list, thread_search (BM25 isolation), thread_read
// ---------------------------------------------------------------------------

#[test]
fn thread_foraging_list_search_read_and_fact_bm25_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("forage.mnemo");

    // Seed two facts and record their exact keyword-only BM25 scores BEFORE
    // ingesting any turns.
    let before_scores: Vec<(String, f32)> = {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();
        db.remember(Memory::new(
            "Pager recovery uses atomic WAL replay with CRC32 frames",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        ))
        .unwrap();
        db.remember(Memory::new(
            "Backup retention keeps seven daily encrypted snapshots",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        ))
        .unwrap();
        db.flush().unwrap();

        let hits = db
            .recall(
                &RecallRequest::new(Vec::new())
                    .keywords("atomic WAL replay")
                    .top_k(5)
                    .track_access(false),
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        hits.into_iter()
            .map(|h| (h.memory.id.to_string(), h.score))
            .collect()
    };

    // Ingest two threads (including many turns repeating "atomic WAL replay",
    // marker-only turns, and essence items) and verify fact BM25 scores are
    // 100% untouched.
    {
        let mut db = Mnemo::open(&p, PW).unwrap();
        let older_turns = vec![
            ThreadTurn {
                turn_id: "o0".into(),
                role: "user".into(),
                content: "Discuss atomic WAL replay design for v9".into(),
                timestamp: Some(1_700_000_100),
            },
            ThreadTurn {
                turn_id: "o1".into(),
                role: "assistant".into(),
                content: "We chose atomic WAL replay with checksummed page headers.".into(),
                timestamp: Some(1_700_000_120),
            },
            ThreadTurn {
                turn_id: "o2".into(),
                role: "user".into(),
                content: "Also check unique_token_xyz99 in the pager.".into(),
                timestamp: Some(1_700_000_140),
            },
        ];
        let o_vecs = vec![
            vec![0.9, 0.1, 0.0, 0.0],
            vec![0.8, 0.2, 0.0, 0.0],
            vec![0.7, 0.3, 0.0, 0.0],
        ];
        db.ingest_thread_with_vectors("claude-code:old", &older_turns, &o_vecs)
            .unwrap();
        db.essence_add(
            EssenceScope::Thread("claude-code:old".into()),
            EssenceSection::Intent,
            "Audit WAL replay safety",
            None,
        )
        .unwrap();

        // Newer thread: 1 leading standalone marker-only turn + 20 real turns
        // repeating "atomic WAL replay" heavily to stress-test BM25 isolation.
        let mut newer_turns = vec![ThreadTurn {
            turn_id: "n-marker".into(),
            role: "assistant".into(),
            content: "[tool_use name=secret_marker_only_tool_abc]".into(),
            timestamp: Some(1_700_005_000),
        }];
        let mut n_vecs = Vec::new();
        for i in 0..20 {
            newer_turns.push(ThreadTurn {
                turn_id: format!("n-{i}"),
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!(
                    "Turn #{i} discussing atomic WAL replay and compact turn foraging detail alpha_{i} {}",
                    "padding ".repeat(20)
                ),
                timestamp: Some(1_700_005_010 + i as i64),
            });
            n_vecs.push(vec![0.0, 0.0, 1.0, 0.0]);
        }
        db.ingest_thread_with_vectors("antigravity:new", &newer_turns, &n_vecs)
            .unwrap();
        db.essence_add(
            EssenceScope::Thread("antigravity:new".into()),
            EssenceSection::State,
            "Foraging primitives implemented",
            None,
        )
        .unwrap();
        db.flush().unwrap();

        // CRITICAL INVARIANT: fact BM25 score & IDF completely untouched!
        let after_hits = db
            .recall(
                &RecallRequest::new(Vec::new())
                    .keywords("atomic WAL replay")
                    .top_k(5)
                    .track_access(false),
            )
            .unwrap();
        let after_scores: Vec<(String, f32)> = after_hits
            .into_iter()
            .map(|h| (h.memory.id.to_string(), h.score))
            .collect();
        assert_eq!(
            before_scores.len(),
            after_scores.len(),
            "fact BM25 hit count must be untouched by archived turns"
        );
        for ((bid, bscore), (aid, ascore)) in before_scores.iter().zip(after_scores.iter()) {
            assert_eq!(bid, aid, "fact BM25 hit ordering must be untouched");
            assert!(
                (bscore - ascore).abs() < 1e-4,
                "fact BM25 score/IDF must be untouched by archived turns (allowing 1s recency tick): before={bscore} after={ascore}"
            );
        }
    }

    // Verify strictly read-only SharedMnemo wrappers + exact byte stability.
    let before_bytes = std::fs::read(&p).unwrap();
    {
        let mut shared = Mnemo::open_shared(&p, PW, SharedOptions::default()).unwrap();

        // 1a. thread_list newest first.
        let list = shared.thread_list(None).unwrap();
        assert_eq!(list.len(), 2, "{list:?}");
        assert_eq!(list[0].thread_id, "antigravity:new");
        assert_eq!(list[0].turn_count, 21); // 1 leading marker + 20 real
        assert_eq!(list[0].real_turn_count, 20);
        assert_eq!(list[0].essence_items, 1);
        assert_eq!(
            list[0].essence_preview.as_deref(),
            Some("Foraging primitives implemented")
        );
        assert_eq!(list[1].thread_id, "claude-code:old");
        assert_eq!(list[1].turn_count, 3);
        assert_eq!(list[1].real_turn_count, 3);
        assert_eq!(
            list[1].essence_preview.as_deref(),
            Some("Audit WAL replay safety")
        );
        assert_eq!(shared.thread_list(Some(1)).unwrap().len(), 1);

        // 1b. thread_search finds exact identifiers, excludes marker-only turns.
        let hits = shared
            .thread_search(&ThreadSearchRequest::new("unique_token_xyz99").top_k(5))
            .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].thread_id, "claude-code:old");
        assert_eq!(hits[0].turn_seq, 2);
        assert!(hits[0].snippet.contains("unique_token_xyz99"), "{hits:?}");

        let marker_hits = shared
            .thread_search(&ThreadSearchRequest::new("secret_marker_only_tool_abc").top_k(5))
            .unwrap();
        assert!(
            marker_hits.is_empty(),
            "marker-only turns must be excluded: {marker_hits:?}"
        );

        // Scoped thread search: exact compound identifier `alpha_12` ranks #1
        // above sibling `alpha_*` turns that only share the `alpha` V2 part.
        let scoped = shared
            .thread_search(
                &ThreadSearchRequest::new("alpha_12")
                    .thread("antigravity:new")
                    .top_k(5),
            )
            .unwrap();
        assert!(!scoped.is_empty());
        assert_eq!(scoped[0].turn_seq, 13); // seq 0 was leading marker
        assert!(scoped[0].snippet.contains("alpha_12"), "{scoped:?}");
        if scoped.len() > 1 {
            assert!(scoped[0].score > scoped[1].score, "{scoped:?}");
        }

        // 1c. thread_read ranged + budget truncation + pagination via next_seq.
        let page1 = shared
            .thread_read("antigravity:new", Some(1), Some(20), 600)
            .unwrap();
        assert_eq!(page1.total_turns_in_range, 20);
        assert!(page1.truncated, "{page1:?}");
        assert!(page1.returned_turns < 20);
        let next = page1.next_seq.expect("truncated read must set next_seq");
        assert!(next > page1.turns.last().unwrap().turn_seq);

        let page2 = shared
            .thread_read("antigravity:new", Some(next), Some(next + 1), 4096)
            .unwrap();
        assert_eq!(page2.returned_turns, 2);
        assert!(!page2.truncated);
        assert_eq!(page2.turns[0].turn_seq, next);
    }

    // CLI thread list / search / read (--format json & text).
    let o_list = mnemo_cmd(
        dir.path(),
        &["thread", "list", p.to_str().unwrap(), "--format", "json"],
    );
    assert!(
        o_list.status.success(),
        "{}",
        String::from_utf8_lossy(&o_list.stderr)
    );
    let list_json: Vec<Value> = serde_json::from_slice(&o_list.stdout).unwrap();
    assert_eq!(list_json.len(), 2);
    assert_eq!(list_json[0]["thread_id"], "antigravity:new");

    let o_search = mnemo_cmd(
        dir.path(),
        &[
            "thread",
            "search",
            p.to_str().unwrap(),
            "--query",
            "unique_token_xyz99",
            "--format",
            "json",
        ],
    );
    assert!(o_search.status.success());
    let search_json: Vec<Value> = serde_json::from_slice(&o_search.stdout).unwrap();
    assert_eq!(search_json.len(), 1);
    assert_eq!(search_json[0]["turn_seq"], 2);

    let o_read = mnemo_cmd(
        dir.path(),
        &[
            "thread",
            "read",
            p.to_str().unwrap(),
            "--thread",
            "antigravity:new",
            "--from-seq",
            "1",
            "--to-seq",
            "10",
            "--max-bytes",
            "500",
            "--format",
            "text",
        ],
    );
    assert!(o_read.status.success());
    let read_text = String::from_utf8_lossy(&o_read.stdout);
    assert!(read_text.contains("[truncated:"), "{read_text}");
    assert!(read_text.contains("--from-seq"), "{read_text}");

    // MCP thread_list, thread_search, thread_read.
    let mut server = Command::new(bin())
        .current_dir(dir.path())
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .args(["serve", p.to_str().unwrap(), "--mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut rd = BufReader::new(server.stdout.take().unwrap());
    let mut ask = |id: u32, method: &str, params: Value| -> Value {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{req}").unwrap();
        let mut line = String::new();
        rd.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    ask(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    let r_tl = ask(
        2,
        "tools/call",
        json!({"name": "thread_list", "arguments": {"limit": 5}}),
    );
    let tl_v: Vec<Value> =
        serde_json::from_str(r_tl["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(tl_v.len(), 2);

    let r_ts = ask(
        3,
        "tools/call",
        json!({"name": "thread_search", "arguments": {"query": "unique_token_xyz99"}}),
    );
    let ts_v: Vec<Value> =
        serde_json::from_str(r_ts["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ts_v.len(), 1);
    assert_eq!(ts_v[0]["thread_id"], "claude-code:old");

    let r_tr = ask(
        4,
        "tools/call",
        json!({"name": "thread_read", "arguments": {"thread": "claude-code:old", "from_seq": 1, "to_seq": 2, "max_bytes": 4096}}),
    );
    let tr_v: Value =
        serde_json::from_str(r_tr["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(tr_v["returned_turns"], 2);
    assert_eq!(tr_v["truncated"], false);
    drop(stdin);
    let _ = server.wait();

    assert_eq!(
        before_bytes,
        std::fs::read(&p).unwrap(),
        "foraging reads must not modify the brain file"
    );
}

// ---------------------------------------------------------------------------
// 2. Zero-API-key 4-phase mnemo consolidate + MCP consolidate prompt
// ---------------------------------------------------------------------------

#[test]
fn consolidate_candidates_text_json_mcp_prompt_and_zero_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("consolidate.mnemo");

    {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "Building v0.24.0 smarter memory",
            None,
        )
        .unwrap();

        // Thread 1: already covered by a keyed fact's provenance (source_thread + source_turns).
        db.ingest_thread_with_vectors(
            "claude-code:done",
            &[ThreadTurn {
                turn_id: "d0".into(),
                role: "user".into(),
                content: "Decided on Argon2id parameters".into(),
                timestamp: Some(1_700_000_100),
            }],
            &[vec![1.0, 0.0, 0.0, 0.0]],
        )
        .unwrap();
        let mut prov_fact = Memory::new(
            "Argon2id parameters locked for v9",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        prov_fact
            .metadata
            .insert(MNEMO_META_SOURCE_THREAD.into(), json!("claude-code:done"));
        prov_fact
            .metadata
            .insert(MNEMO_META_SOURCE_TURNS.into(), json!("0..0"));
        db.remember_keyed(prov_fact, "decision.argon2").unwrap();

        // Thread 2: unconsolidated real turns.
        db.ingest_thread_with_vectors(
            "antigravity:fresh",
            &[
                ThreadTurn {
                    turn_id: "f0".into(),
                    role: "user".into(),
                    content: "Should we use zero-API-key consolidation packets?".into(),
                    timestamp: Some(1_700_010_000),
                },
                ThreadTurn {
                    turn_id: "f1".into(),
                    role: "assistant".into(),
                    content: "Yes, Orient -> Gather -> Deltas -> Verify keeps it local.".into(),
                    timestamp: Some(1_700_010_010),
                },
            ],
            &[vec![0.0, 1.0, 0.0, 0.0], vec![0.0, 0.9, 0.1, 0.0]],
        )
        .unwrap();

        // Near-duplicate unkeyed pair.
        let mut dup1 = Memory::new(
            "Production database uses PostgreSQL 16 cluster",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        );
        dup1.created_at = 1_700_000_000;
        let mut dup2 = Memory::new(
            "Production database uses PostgreSQL 16 cluster.",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.999, 0.03],
        );
        dup2.created_at = 1_700_000_500;
        db.remember(dup1).unwrap();
        db.remember(dup2).unwrap();

        // Expired fact.
        let mut exp = Memory::new(
            "Old canary endpoint",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.0, 1.0],
        )
        .with_ttl(60);
        exp.created_at -= 7_200;
        db.remember(exp).unwrap();

        // Private fact (must NEVER appear in default consolidate output).
        let mut priv_m = Memory::new(
            "TOP_SECRET_PRIVATE_CONSOLIDATE_TOKEN",
            MemoryType::Semantic,
            vec![0.5, 0.5, 0.5, 0.5],
        );
        priv_m
            .metadata
            .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
        db.remember(priv_m).unwrap();

        db.flush().unwrap();
    }

    let before_bytes = std::fs::read(&p).unwrap();
    let snaps_before = Mnemo::open(&p, PW).unwrap().snapshots().len();

    // CLI text mode (`--candidates --format text`).
    let o_txt = mnemo_cmd(
        dir.path(),
        &[
            "consolidate",
            p.to_str().unwrap(),
            "--candidates",
            "--format",
            "text",
        ],
    );
    assert!(
        o_txt.status.success(),
        "{}",
        String::from_utf8_lossy(&o_txt.stderr)
    );
    let txt = String::from_utf8_lossy(&o_txt.stdout);
    assert!(txt.contains("## 1. Orient"), "{txt}");
    assert!(txt.contains("## 2. Gather"), "{txt}");
    assert!(txt.contains("## 3. Deltas"), "{txt}");
    assert!(txt.contains("## 4. Verify"), "{txt}");
    assert!(txt.contains("antigravity:fresh"), "{txt}");
    assert!(!txt.contains("claude-code:done"), "{txt}");
    assert!(
        !txt.contains("TOP_SECRET_PRIVATE_CONSOLIDATE_TOKEN"),
        "{txt}"
    );

    // CLI JSON mode (`--candidates --format json`).
    let o_json = mnemo_cmd(
        dir.path(),
        &[
            "consolidate",
            p.to_str().unwrap(),
            "--candidates",
            "--format",
            "json",
        ],
    );
    assert!(o_json.status.success());
    let doc: Value = serde_json::from_slice(&o_json.stdout).unwrap();
    assert_eq!(
        doc["gather"]["thread_candidates"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        doc["gather"]["thread_candidates"][0]["thread_id"],
        "antigravity:fresh"
    );
    assert_eq!(
        doc["gather"]["duplicate_pairs"].as_array().unwrap().len(),
        1
    );
    assert!(
        doc["gather"]["stale_items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["what"] == "expired"),
        "{doc}"
    );

    // Rust API `--since` filter excludes turns older than cutoff.
    {
        let mut db = Mnemo::open(&p, PW).unwrap();
        let opts = ConsolidateOptions::default().since(Some(1_800_000_000));
        let pkt = db.consolidate_candidates(&opts).unwrap();
        assert!(pkt.gather.thread_candidates.is_empty());
    }

    // MCP `prompts/list` + `prompts/get` for `consolidate`.
    let mut server = Command::new(bin())
        .current_dir(dir.path())
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .args(["serve", p.to_str().unwrap(), "--mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut rd = BufReader::new(server.stdout.take().unwrap());
    let mut ask = |id: u32, method: &str, params: Value| -> Value {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{req}").unwrap();
        let mut line = String::new();
        rd.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let init = ask(1, "initialize", json!({"protocolVersion": "2025-06-18"}));
    assert!(
        init["result"]["capabilities"]["prompts"].is_object(),
        "{init}"
    );
    let plist = ask(2, "prompts/list", json!({}));
    assert!(
        plist["result"]["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pr| pr["name"] == "consolidate"),
        "{plist}"
    );
    let pget = ask(
        3,
        "prompts/get",
        json!({"name": "consolidate", "arguments": {"budget": "6144"}}),
    );
    let ptext = pget["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(ptext.contains("## 1. Orient"), "{ptext}");
    assert!(ptext.contains("## 2. Gather"), "{ptext}");
    assert!(ptext.contains("## 3. Deltas"), "{ptext}");
    assert!(ptext.contains("## 4. Verify"), "{ptext}");
    assert!(ptext.contains("antigravity:fresh"), "{ptext}");
    assert!(
        !ptext.contains("TOP_SECRET_PRIVATE_CONSOLIDATE_TOKEN"),
        "{ptext}"
    );
    drop(stdin);
    let _ = server.wait();

    // Strictly read-only: zero bytes changed, zero wal_seq / snapshot bump.
    assert_eq!(before_bytes, std::fs::read(&p).unwrap());
    assert_eq!(snaps_before, Mnemo::open(&p, PW).unwrap().snapshots().len());
}

// ---------------------------------------------------------------------------
// 3. Privacy-safe `mnemo snapshots diff <TXN_A> <TXN_B>`
// ---------------------------------------------------------------------------

#[test]
fn snapshots_diff_accuracy_privacy_and_zero_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("snapdiff.mnemo");

    let (txn1, txn2) = {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();

        let _keep = db
            .remember(Memory::new(
                "Unchanged baseline fact",
                MemoryType::Semantic,
                vec![1.0, 0.0, 0.0, 0.0],
            ))
            .unwrap();
        let to_mod = db
            .remember(Memory::new(
                "Fact before edit",
                MemoryType::Semantic,
                vec![0.0, 1.0, 0.0, 0.0],
            ))
            .unwrap();
        let (_to_sup, _) = db
            .remember_keyed(
                Memory::new(
                    "Version 1 of keyed fact",
                    MemoryType::Semantic,
                    vec![0.0, 0.0, 1.0, 0.0],
                ),
                "release.current",
            )
            .unwrap();
        let to_del = db
            .remember(Memory::new(
                "Fact to be deleted",
                MemoryType::Semantic,
                vec![0.0, 0.0, 0.0, 1.0],
            ))
            .unwrap();
        let mut priv1 = Memory::new(
            "SECRET_PRIVATE_ALPHA",
            MemoryType::Semantic,
            vec![0.5, 0.5, 0.0, 0.0],
        );
        priv1
            .metadata
            .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
        let priv1_id = db.remember(priv1).unwrap();
        db.flush().unwrap();
        let t1 = db.snapshots().last().unwrap().txn_id;

        // Mutate between txn1 and txn2:
        // 1. Modify public fact `to_mod`
        db.update(
            &to_mod,
            MemoryPatch {
                content: Some("Fact after edit".into()),
                vector: Some(vec![0.0, 1.0, 0.0, 0.0]),
                ..Default::default()
            },
        )
        .unwrap();
        // 2. Supersede `release.current` (marks old record Superseded, adds new record Added)
        db.remember_keyed(
            Memory::new(
                "Version 2 of keyed fact",
                MemoryType::Semantic,
                vec![0.0, 0.0, 1.0, 0.0],
            ),
            "release.current",
        )
        .unwrap();
        // 3. Delete `to_del`
        db.delete(&to_del).unwrap();
        // 4. Add a new public fact
        db.remember(Memory::new(
            "Brand new public fact",
            MemoryType::Semantic,
            vec![0.0, 0.5, 0.5, 0.0],
        ))
        .unwrap();
        // 5. Modify existing private record + add a new private record
        db.update(
            &priv1_id,
            MemoryPatch {
                content: Some("SECRET_PRIVATE_GAMMA".into()),
                vector: Some(vec![0.5, 0.5, 0.0, 0.0]),
                ..Default::default()
            },
        )
        .unwrap();
        let mut priv2 = Memory::new(
            "SECRET_PRIVATE_BETA",
            MemoryType::Semantic,
            vec![0.5, 0.0, 0.5, 0.0],
        );
        priv2
            .metadata
            .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
        db.remember(priv2).unwrap();

        db.flush().unwrap();
        let t2 = db.snapshots().last().unwrap().txn_id;
        (t1, t2)
    };

    let before_bytes = std::fs::read(&p).unwrap();

    // Library API (`SharedMnemo::snapshot_diff`) default privacy-safe mode.
    {
        let mut shared = Mnemo::open_shared(&p, PW, SharedOptions::default()).unwrap();
        let d = shared.snapshot_diff(txn1, txn2, false).unwrap();
        assert_eq!(d.txn_a, txn1);
        assert_eq!(d.txn_b, txn2);
        assert_eq!(d.added, 2, "{d:?}"); // Version 2 + Brand new public fact
        assert_eq!(d.modified, 1, "{d:?}"); // to_mod
        assert_eq!(d.superseded, 1, "{d:?}"); // Version 1
        assert_eq!(d.deleted, 1, "{d:?}"); // to_del
        assert_eq!(d.private_omitted, 2, "{d:?}"); // priv1 modified + priv2 added
        assert!(!d.include_private);
        let all_json = serde_json::to_string(&d).unwrap();
        assert!(!all_json.contains("SECRET_PRIVATE_ALPHA"), "{all_json}");
        assert!(!all_json.contains("SECRET_PRIVATE_BETA"), "{all_json}");
        assert!(!all_json.contains("SECRET_PRIVATE_GAMMA"), "{all_json}");
        assert!(d
            .entries
            .iter()
            .any(|e| e.change == SnapshotDiffKind::Added));
        assert!(d
            .entries
            .iter()
            .any(|e| e.change == SnapshotDiffKind::Modified));
        assert!(d
            .entries
            .iter()
            .any(|e| e.change == SnapshotDiffKind::Superseded));
        assert!(d
            .entries
            .iter()
            .any(|e| e.change == SnapshotDiffKind::Deleted));
    }

    // CLI default (`mnemo snapshots diff <path> <txn1> <txn2> --format json|text`).
    let t1_s = txn1.to_string();
    let t2_s = txn2.to_string();
    let o_def_json = mnemo_cmd(
        dir.path(),
        &[
            "snapshots",
            "diff",
            p.to_str().unwrap(),
            &t1_s,
            &t2_s,
            "--format",
            "json",
        ],
    );
    assert!(
        o_def_json.status.success(),
        "{}",
        String::from_utf8_lossy(&o_def_json.stderr)
    );
    let def_raw = String::from_utf8_lossy(&o_def_json.stdout);
    assert!(!def_raw.contains("SECRET_PRIVATE_"), "{def_raw}");
    let def_v: Value = serde_json::from_str(&def_raw).unwrap();
    assert_eq!(def_v["private_omitted"], 2);
    assert_eq!(def_v["added"], 2);
    assert_eq!(def_v["modified"], 1);
    assert_eq!(def_v["superseded"], 1);
    assert_eq!(def_v["deleted"], 1);

    let o_def_txt = mnemo_cmd(
        dir.path(),
        &[
            "snapshots",
            "diff",
            p.to_str().unwrap(),
            &t1_s,
            &t2_s,
            "--format",
            "text",
        ],
    );
    assert!(o_def_txt.status.success());
    let txt = String::from_utf8_lossy(&o_def_txt.stdout);
    assert!(txt.contains("2 private omitted"), "{txt}");
    assert!(!txt.contains("SECRET_PRIVATE_"), "{txt}");

    // CLI with `--include-private`: shows private records cleanly.
    let o_priv = mnemo_cmd(
        dir.path(),
        &[
            "snapshots",
            "diff",
            p.to_str().unwrap(),
            &t1_s,
            &t2_s,
            "--include-private",
            "--format",
            "json",
        ],
    );
    assert!(o_priv.status.success());
    let priv_raw = String::from_utf8_lossy(&o_priv.stdout);
    assert!(priv_raw.contains("SECRET_PRIVATE_BETA"), "{priv_raw}");
    assert!(priv_raw.contains("SECRET_PRIVATE_GAMMA"), "{priv_raw}");
    let priv_v: Value = serde_json::from_str(&priv_raw).unwrap();
    assert_eq!(priv_v["private_omitted"], 0);
    assert_eq!(priv_v["added"], 3);
    assert_eq!(priv_v["modified"], 2);

    // Existing `mnemo snapshots <path>` listing still works unchanged.
    let o_list = mnemo_cmd(dir.path(), &["snapshots", p.to_str().unwrap()]);
    assert!(o_list.status.success());
    let list_out = String::from_utf8_lossy(&o_list.stdout);
    assert!(
        list_out.contains(&t1_s) && list_out.contains(&t2_s),
        "{list_out}"
    );

    // Strictly read-only: file bytes 100% unchanged.
    assert_eq!(before_bytes, std::fs::read(&p).unwrap());
}
