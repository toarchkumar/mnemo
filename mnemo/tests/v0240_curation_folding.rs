//! v0.24.0 (`v0240-1`): integration tests for:
//! 1. Marker-only turn folding at save/ingest and during `mnemo compact`, plus
//!    harness-only turn skip (`<task-notification>`, `<SYSTEM_MESSAGE>`).
//! 2. Unified `--expires`, typed `--ref`, `--link`, L0->L2 provenance
//!    (`--source-thread`, `--source-turns`), and expiry + git-anchored `mnemo stale`.
//! 3. Safe near-duplicate detection & merge (`Mnemo::find_duplicates`,
//!    `Mnemo::apply_dedupe`, `mnemo dedupe`).
//! 4. Essence resolved-item folding (`- +N resolved (essence render --all)` vs
//!    `--all` / MCP `include_resolved: true`).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    is_harness_only_turn, local_repo_file_ref, parse_duration_secs, DedupeOptions, EssenceScope,
    EssenceSection, KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, ThreadTurn,
    FOLDED_MARKER_SUMMARY_MAX_BYTES, MNEMO_META_FOLDED_TURN_IDS, MNEMO_META_LINKS, MNEMO_META_REFS,
    MNEMO_META_SOURCE_THREAD, MNEMO_META_SOURCE_TURNS, MNEMO_META_SUPERSEDED_BY,
    MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};

const PW: &str = "v0240-curation-folding-passphrase";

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

/// Write a tiny 4-dim deterministic Python embedder script into `dir` so CLI
/// `remember`/`update`/`hook` tests never touch the network or built-in model.
fn write_test_embedder(dir: &Path) -> String {
    let script = dir.join("embed4.py");
    std::fs::write(
        &script,
        r#"import sys, json, math
for line in sys.stdin:
    s = json.loads(line)
    if isinstance(s, dict):
        s = s.get("text", "")
    v = [1.0, 0.25, 0.1, 0.05]
    n = math.sqrt(sum(x*x for x in v))
    print(json.dumps([x/n for x in v]), flush=True)
"#,
    )
    .unwrap();
    let py = if cfg!(windows) { "python" } else { "python3" };
    format!("{py} \"{}\"", script.display())
}

// ---------------------------------------------------------------------------
// 1. Marker-only turn folding (save + compact) & harness-only turn skip
// ---------------------------------------------------------------------------

#[test]
fn marker_folding_50_step_run_capped_at_512b_and_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("fold50.mnemo");
    let mut db = Mnemo::create(&p, PW, cfg()).unwrap();

    let mut turns = Vec::new();
    turns.push(ThreadTurn {
        turn_id: "step-0".into(),
        role: "user".into(),
        content: "Inspect the codebase and run tests".into(),
        timestamp: Some(1_800_000_000),
    });
    // 50 consecutive marker-only tool turns across many distinct long tool names.
    for i in 1..=50 {
        let tool_name = match i % 15 {
            0 => "mcp__mnemo__very_long_tool_name_alpha_inspection_step",
            1 => "mcp__mnemo__very_long_tool_name_beta_verification_step",
            2 => "mcp__mnemo__very_long_tool_name_gamma_diagnostics_step",
            3 => "mcp__mnemo__very_long_tool_name_delta_compaction_step",
            4 => "mcp__mnemo__very_long_tool_name_epsilon_recall_step",
            5 => "mcp__mnemo__very_long_tool_name_zeta_snapshot_step",
            6 => "mcp__mnemo__very_long_tool_name_eta_manifest_step",
            7 => "mcp__mnemo__very_long_tool_name_theta_essence_step",
            8 => "mcp__mnemo__very_long_tool_name_iota_finding_step",
            9 => "mcp__mnemo__very_long_tool_name_kappa_thread_step",
            10 => "read_file",
            11 => "run_command",
            12 => "edit_file",
            13 => "grep_search",
            _ => "view_file",
        };
        turns.push(ThreadTurn {
            turn_id: format!("step-{i}"),
            role: "assistant".into(),
            content: format!("[tool_use name={tool_name}]"),
            timestamp: Some(1_800_000_000 + i as i64),
        });
    }
    turns.push(ThreadTurn {
        turn_id: "step-51".into(),
        role: "assistant".into(),
        content: "All tests passed.".into(),
        timestamp: Some(1_800_000_060),
    });

    assert_eq!(db.ingest_thread_new_turns("agy:t1", &turns).unwrap(), 2);
    let texts = db.ingest_thread_texts("agy:t1", &turns).unwrap();
    // Real-text embeddings remain pure (no folded marker text appended).
    assert_eq!(
        texts,
        ["Inspect the codebase and run tests", "All tests passed."]
    );
    let vecs = vec![vec![1.0, 0.0, 0.0, 0.0], vec![0.0, 1.0, 0.0, 0.0]];
    let r = db
        .ingest_thread_with_vectors("agy:t1", &turns, &vecs)
        .unwrap();
    assert_eq!(r.added_records, 2);
    db.flush().unwrap();

    let exported = db.thread_export("agy:t1").unwrap();
    assert_eq!(exported.len(), 2);
    let (head, summary_line) = exported[0].content.split_once('\n').unwrap();
    assert_eq!(head, "Inspect the codebase and run tests");
    assert!(
        summary_line.starts_with("[folded 50 tool steps: ") && summary_line.ends_with(']'),
        "{summary_line}"
    );
    assert!(
        summary_line.len() <= FOLDED_MARKER_SUMMARY_MAX_BYTES,
        "summary exceeded 512 bytes: {} bytes: {summary_line}",
        summary_line.len()
    );
    // All 50 folded turn IDs are recorded on step-0.
    let folded_ids = exported[0]
        .metadata
        .get(MNEMO_META_FOLDED_TURN_IDS)
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(folded_ids.len(), 50);

    // Reopen and re-ingest: 100% idempotent (0 added, 52 skipped).
    db.close().unwrap();
    let mut db = Mnemo::open(&p, PW).unwrap();
    let r2 = db
        .ingest_thread_with_vectors("agy:t1", &turns, &[])
        .unwrap();
    assert_eq!(r2.added_records, 0);
    assert_eq!(r2.skipped_existing_turns, 52);
}

#[test]
fn compact_folds_legacy_unfolded_marker_turns_preserving_vectors_and_idempotence() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("legacy_markers.mnemo");
    let real_vec = vec![0.6f32, 0.8, 0.0, 0.0];

    {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();

        // Simulate incremental saves (each marker turn arriving in a separate
        // batch after `t0`, or a pre-v0.24.0 brain with standalone marker-only
        // turn records): 1 real turn followed by 4 separate marker-only turn
        // records in `th-1`, plus 2 separate leading marker-only turn records
        // in `th-2`.
        db.ingest_thread_with_vectors(
            "th-1",
            &[ThreadTurn {
                turn_id: "t0".into(),
                role: "user".into(),
                content: "Investigating auth".into(),
                timestamp: Some(1_700_000_000),
            }],
            std::slice::from_ref(&real_vec),
        )
        .unwrap();

        for (seq, (tid, body)) in [
            ("t1", "[thinking]"),
            ("t2", "[tool_use name=read_file]"),
            ("t3", "[tool_result ok, 128 bytes]"),
            ("t4", "[tool_use name=read_file]"),
        ]
        .into_iter()
        .enumerate()
        {
            db.ingest_thread_with_vectors(
                "th-1",
                &[ThreadTurn {
                    turn_id: tid.into(),
                    role: "assistant".into(),
                    content: body.into(),
                    timestamp: Some(1_700_000_001 + seq as i64),
                }],
                &[],
            )
            .unwrap();
        }

        // Thread th-2: leading 2 marker-only turns saved in separate batches.
        for (seq, (tid, body)) in [("l0", "[thinking]"), ("l1", "[tool_use name=Bash]")]
            .into_iter()
            .enumerate()
        {
            db.ingest_thread_with_vectors(
                "th-2",
                &[ThreadTurn {
                    turn_id: tid.into(),
                    role: "assistant".into(),
                    content: body.into(),
                    timestamp: Some(1_700_000_100 + seq as i64),
                }],
                &[],
            )
            .unwrap();
        }

        db.flush().unwrap();
    }

    // Compact folds 4 records in th-1 + 1 record in th-2 = 5 folded marker turns.
    let rep1 = Mnemo::compact_file(p.to_str().unwrap(), PW).unwrap();
    assert_eq!(rep1.folded_marker_turns, 5, "{rep1:?}");
    assert_eq!(rep1.before - rep1.after, 5, "{rep1:?}");

    {
        let mut db = Mnemo::open(&p, PW).unwrap();
        let th1 = db.thread_export("th-1").unwrap();
        assert_eq!(th1.len(), 1);
        assert!(
            th1[0]
                .content
                .contains("Investigating auth\n[folded 4 tool steps: read_file x2"),
            "{}",
            th1[0].content
        );
        // Real-text vector preserved untouched (fp16 tolerance).
        for (got, want) in th1[0].vector.iter().zip(real_vec.iter()) {
            assert!((got - want).abs() < 1e-2, "vector drifted: {got} vs {want}");
        }
        let th2 = db.thread_export("th-2").unwrap();
        assert_eq!(th2.len(), 1);
        assert_eq!(
            th2[0].content,
            "[folded 2 tool steps: Bash x1, thinking x1]"
        );

        // Re-ingesting the original 5 turns of th-1 skips all 5 idempotently.
        let orig = vec![
            ThreadTurn {
                turn_id: "t0".into(),
                role: "user".into(),
                content: "Investigating auth".into(),
                timestamp: Some(1_700_000_000),
            },
            ThreadTurn {
                turn_id: "t1".into(),
                role: "assistant".into(),
                content: "[thinking]".into(),
                timestamp: Some(1_700_000_001),
            },
            ThreadTurn {
                turn_id: "t2".into(),
                role: "assistant".into(),
                content: "[tool_use name=read_file]".into(),
                timestamp: Some(1_700_000_002),
            },
            ThreadTurn {
                turn_id: "t3".into(),
                role: "user".into(),
                content: "[tool_result ok, 128 bytes]".into(),
                timestamp: Some(1_700_000_003),
            },
            ThreadTurn {
                turn_id: "t4".into(),
                role: "assistant".into(),
                content: "[tool_use name=read_file]".into(),
                timestamp: Some(1_700_000_004),
            },
        ];
        let r = db.ingest_thread_with_vectors("th-1", &orig, &[]).unwrap();
        assert_eq!(r.added_records, 0);
        assert_eq!(r.skipped_existing_turns, 5);
    }

    // Second compact is a complete no-op (`folded_marker_turns == 0`).
    let rep2 = Mnemo::compact_file(p.to_str().unwrap(), PW).unwrap();
    assert_eq!(rep2.folded_marker_turns, 0, "{rep2:?}");
    assert_eq!(rep2.before, rep2.after, "{rep2:?}");
}

#[test]
fn harness_only_wrapper_turns_are_detected_and_skipped() {
    assert!(is_harness_only_turn(
        "<task-notification><task-id>abc</task-id><status>completed</status></task-notification>"
    ));
    assert!(is_harness_only_turn(
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n<SYSTEM_MESSAGE>\n[Message] task finished\n</SYSTEM_MESSAGE>"
    ));
    assert!(is_harness_only_turn(
        "<SYSTEM_MESSAGE>ping</SYSTEM_MESSAGE>"
    ));
    assert!(!is_harness_only_turn(
        "Please fix the bug in auth.rs\n<SYSTEM_MESSAGE>note</SYSTEM_MESSAGE>"
    ));
    assert!(!is_harness_only_turn("Regular user message"));
}

// ---------------------------------------------------------------------------
// 2. Unified --expires, typed --ref, --link, provenance, and git-anchored stale
// ---------------------------------------------------------------------------

#[test]
fn parse_duration_and_ref_classifier_cover_all_artifact_types() {
    assert_eq!(parse_duration_secs("30m").unwrap(), 1_800);
    assert_eq!(parse_duration_secs("24h").unwrap(), 86_400);
    assert_eq!(parse_duration_secs("7d").unwrap(), 7 * 86_400);
    assert_eq!(parse_duration_secs("2w").unwrap(), 14 * 86_400);
    assert_eq!(parse_duration_secs("90s").unwrap(), 90);
    assert_eq!(parse_duration_secs("120").unwrap(), 120);
    assert!(parse_duration_secs("0s").is_err());
    assert!(parse_duration_secs("-5d").is_err());
    assert!(parse_duration_secs("abc").is_err());

    // Local repo file refs (including RB-024.3 line/range/col, #anchor, and @rev).
    assert_eq!(
        local_repo_file_ref("mnemo/src/lib.rs"),
        Some("mnemo/src/lib.rs")
    );
    assert_eq!(
        local_repo_file_ref("file:mnemo/src/lib.rs"),
        Some("mnemo/src/lib.rs")
    );
    assert_eq!(
        local_repo_file_ref("mnemo/src/mcp.rs:1710-1724"),
        Some("mnemo/src/mcp.rs")
    );
    assert_eq!(
        local_repo_file_ref("mnemo/src/mcp.rs:1710:5"),
        Some("mnemo/src/mcp.rs")
    );
    assert_eq!(
        local_repo_file_ref("mnemo/src/mcp.rs:1710-1724:5"),
        Some("mnemo/src/mcp.rs")
    );
    assert_eq!(local_repo_file_ref("Cargo.toml:12"), Some("Cargo.toml"));
    assert_eq!(
        local_repo_file_ref("file:mnemo/src/mcp.rs#L10-L20"),
        Some("mnemo/src/mcp.rs")
    );
    assert_eq!(
        local_repo_file_ref("mnemo/src/mcp.rs#L10-L20"),
        Some("mnemo/src/mcp.rs")
    );
    assert_eq!(
        local_repo_file_ref("file:src/lib.rs@ae73e2a"),
        Some("src/lib.rs")
    );
    assert_eq!(
        local_repo_file_ref("file:src/lib.rs@ae73e2a#L10"),
        Some("src/lib.rs")
    );
    // Artifact-agnostic non-file refs and pathspec magic cleanly skipped.
    for non_file in [
        "git:ae73e2a",
        "pr:226",
        "doc:prd@v3",
        "campaign:q4-launch",
        "url:https://emnemo.com",
        "https://emnemo.com/docs",
        "ticket:ENG-42",
        "/etc/passwd",
        "../escape.txt",
        "file:../escape.txt",
        "C:\\Windows\\system32",
        ":(top)",
        ":(glob)*.rs",
        "file::(invalid)foo",
    ] {
        assert_eq!(
            local_repo_file_ref(non_file),
            None,
            "should skip {non_file}"
        );
    }
}

/// RB-024.3: `stale_refs` must resolve `path:line`, `path#L10-L20`, and
/// `file:path@sha` to the real repo file without false `ref deleted`, ignore
/// leading `:` pathspec-magic refs without poisoning the git status batch, and
/// refuse symlink escapes pointing outside the repository root.
#[test]
fn rb024_3_stale_refs_anchors_revs_pathspec_and_symlink_escape() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let outside = dir.path().join("outside.txt");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(&outside, "secret outside repo\n").unwrap();
    std::fs::write(repo.join("src/auth.rs"), "pub fn check() {}\n").unwrap();

    // Init git repo with an old commit so `src/auth.rs` is clean & committed.
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", "2024-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2024-01-01T00:00:00Z")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {:?}", args, out);
    };
    run_git(&["init", "-q"]);
    run_git(&["add", "src/auth.rs"]);
    run_git(&["commit", "-q", "-m", "initial"]);

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, repo.join("src/escape_link.txt")).unwrap();

    let brain = dir.path().join("rb024_3.mnemo");
    let mut db = Mnemo::create(&brain, PW, cfg()).unwrap();
    let mut m_refs = Memory::new(
        "Auth check references",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m_refs.metadata.insert(
        "_mnemo.refs".into(),
        Value::Array(vec![
            Value::String("src/auth.rs:1-1".into()),
            Value::String("src/auth.rs#L1-L2".into()),
            Value::String("file:src/auth.rs@HEAD".into()),
            Value::String(":(invalid)poison".into()),
            Value::String("file::(top)poison".into()),
        ]),
    );
    db.remember(m_refs).unwrap();

    #[cfg(unix)]
    {
        let mut m_sym = Memory::new(
            "Symlink escape ref",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        m_sym.metadata.insert(
            "_mnemo.refs".into(),
            Value::Array(vec![Value::String("src/escape_link.txt".into())]),
        );
        db.remember(m_sym).unwrap();
    }
    db.flush().unwrap();

    // Clean committed file + pathspec-magic refs + symlink escape: ZERO false positives!
    let stale_clean = db.stale_refs(&repo).unwrap();
    assert!(
        stale_clean.is_empty(),
        "expected 0 stale refs on clean repo (no false ref deleted or symlink leak): {stale_clean:?}"
    );

    // Dirty `src/auth.rs`: stale_refs MUST report `ref modified (src/auth.rs)`
    // even though pathspec-magic refs sit in the same brain!
    std::fs::write(repo.join("src/auth.rs"), "pub fn check() { /* dirty */ }\n").unwrap();
    let stale_dirty = db.stale_refs(&repo).unwrap();
    assert!(
        stale_dirty
            .iter()
            .any(|s| s.what == "ref modified (src/auth.rs)"),
        "dirty file ref must be detected: {stale_dirty:?}"
    );
    assert!(
        !stale_dirty.iter().any(|s| s.what.contains("escape_link")),
        "outside symlink must never be classified as an in-repo file: {stale_dirty:?}"
    );
}

#[test]
fn cli_and_mcp_expires_refs_links_provenance_and_git_anchored_stale() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let embed = write_test_embedder(dir.path());

    // Init a real git repo in `repo`.
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            o.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&o.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("src/tracked.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();
    std::fs::write(repo.join("src/to_delete.rs"), "pub fn gone() {}\n").unwrap();
    git(&["add", "src/tracked.rs", "src/to_delete.rs"]);
    git(&["commit", "-q", "-m", "initial"]);

    let brain = repo.join("brain.mnemo");
    Mnemo::create(&brain, PW, cfg()).unwrap().close().unwrap();

    // 1. CLI `remember` with --expires, typed --ref, --link, --source-thread, --source-turns.
    let o = mnemo_cmd(
        &repo,
        &[
            "remember",
            brain.to_str().unwrap(),
            "--text",
            "Tracked module notes",
            "--expires",
            "7d",
            "--ref",
            "src/tracked.rs",
            "--ref",
            "file:src/to_delete.rs",
            "--ref",
            "doc:prd@v3",
            "--ref",
            "url:https://emnemo.com",
            "--ref",
            "pr:226",
            "--ref",
            "git:ae73e2a",
            "--ref",
            "campaign:q4",
            "--ref",
            "ticket:ENG-42",
            "--link",
            "decision.roadmap-order",
            "--source-thread",
            "claude-code:s99",
            "--source-turns",
            "10..24",
            "--embed-cmd",
            &embed,
            "--embed-name",
            "test-4",
        ],
    );
    assert!(
        o.status.success(),
        "remember failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let mem_id = String::from_utf8_lossy(&o.stdout).trim().to_string();

    {
        let mut db = Mnemo::open(&brain, PW).unwrap();
        let ulid = mnemo_engine::Ulid::from_string(&mem_id).unwrap();
        let m = db.get(&ulid).unwrap();
        // Unified onto ttl_secs (7d = 604_800s).
        assert_eq!(m.ttl_secs, Some(7 * 86_400));
        assert_eq!(
            m.metadata.get(MNEMO_META_SOURCE_THREAD),
            Some(&json!("claude-code:s99"))
        );
        assert_eq!(
            m.metadata.get(MNEMO_META_SOURCE_TURNS),
            Some(&json!("10..24"))
        );
        assert_eq!(
            m.metadata.get(MNEMO_META_LINKS),
            Some(&json!(["decision.roadmap-order"]))
        );
        let refs = m.metadata.get(MNEMO_META_REFS).unwrap().as_array().unwrap();
        assert_eq!(refs.len(), 8);
    }

    // Before any file changes, `mnemo stale --format json` reports empty.
    let o_clean = mnemo_cmd(
        &repo,
        &["stale", brain.to_str().unwrap(), "--format", "json"],
    );
    assert!(o_clean.status.success());
    let rows_clean: Vec<Value> = serde_json::from_slice(&o_clean.stdout).unwrap();
    assert!(rows_clean.is_empty(), "{rows_clean:?}");

    // Modify `src/tracked.rs` and delete `src/to_delete.rs`.
    std::fs::write(repo.join("src/tracked.rs"), "pub fn v() -> u32 { 2 }\n").unwrap();
    std::fs::remove_file(repo.join("src/to_delete.rs")).unwrap();

    // Add an already-expired memory directly to verify `mnemo stale` surfaces expiry.
    {
        let mut db = Mnemo::open(&brain, PW).unwrap();
        let mut expired = Memory::new(
            "Temporary staging endpoint",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        )
        .with_ttl(60);
        expired.created_at -= 3_600;
        db.remember(expired).unwrap();
        db.flush().unwrap();
    }

    // Check `--format json` and `--format text` (alias for table).
    let o_json = mnemo_cmd(
        &repo,
        &["stale", brain.to_str().unwrap(), "--format", "json"],
    );
    assert!(
        o_json.status.success(),
        "{}",
        String::from_utf8_lossy(&o_json.stderr)
    );
    let rows: Vec<Value> = serde_json::from_slice(&o_json.stdout).unwrap();
    let whats: Vec<&str> = rows.iter().filter_map(|r| r["what"].as_str()).collect();
    assert!(whats.contains(&"expired"), "{whats:?}");
    assert!(
        whats.contains(&"ref modified (src/tracked.rs)"),
        "{whats:?}"
    );
    assert!(
        whats.contains(&"ref deleted (src/to_delete.rs)"),
        "{whats:?}"
    );
    // Non-file refs (`doc:`, `url:`, `pr:`, `git:`, `campaign:`, `ticket:`) were cleanly skipped.
    assert_eq!(rows.len(), 3, "{rows:?}");

    let o_text = mnemo_cmd(
        &repo,
        &["stale", brain.to_str().unwrap(), "--format", "text"],
    );
    assert!(o_text.status.success());
    let stdout = String::from_utf8_lossy(&o_text.stdout);
    assert!(stdout.contains("ref modified (src/tracked.rs)"), "{stdout}");
    assert!(
        stdout.contains("ref deleted (src/to_delete.rs)"),
        "{stdout}"
    );
    assert!(stdout.contains("expired"), "{stdout}");

    // Running `mnemo stale` from a non-git directory cleanly skips git checks without error.
    let non_git = dir.path().join("outside");
    std::fs::create_dir_all(&non_git).unwrap();
    let o_nongit = mnemo_cmd(
        &non_git,
        &["stale", brain.to_str().unwrap(), "--format", "json"],
    );
    assert!(
        o_nongit.status.success(),
        "{}",
        String::from_utf8_lossy(&o_nongit.stderr)
    );
    let rows_ng: Vec<Value> = serde_json::from_slice(&o_nongit.stdout).unwrap();
    // Only the expired memory appears; git refs cleanly skipped.
    assert_eq!(rows_ng.len(), 1, "{rows_ng:?}");
    assert_eq!(rows_ng[0]["what"], "expired");

    // 2. MCP `remember` and `update` with `expires`, `refs`, `links`, `source_thread`, `source_turns`.
    let mut server = Command::new(bin())
        .current_dir(&repo)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .args(["serve", brain.to_str().unwrap(), "--mcp"])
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
    let r_rem = ask(
        2,
        "tools/call",
        json!({
            "name": "remember",
            "arguments": {
                "content": "MCP provenance fact",
                "memory_type": "semantic",
                "vector": [0.0, 0.0, 1.0, 0.0],
                "expires": "24h",
                "refs": ["doc:design@v2", "src/tracked.rs"],
                "links": [mem_id],
                "source_thread": "antigravity:conv-1",
                "source_turns": "1..5"
            }
        }),
    );
    let rem_payload: Value =
        serde_json::from_str(r_rem["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let mcp_id = rem_payload["id"].as_str().unwrap().to_string();

    // Mutual exclusion: both `expires` and `ttl_secs` rejected.
    let r_bad = ask(
        3,
        "tools/call",
        json!({
            "name": "remember",
            "arguments": {
                "content": "bad",
                "memory_type": "semantic",
                "vector": [0.0, 0.0, 1.0, 0.0],
                "expires": "1h",
                "ttl_secs": 3600
            }
        }),
    );
    assert!(r_bad.get("error").is_some(), "{r_bad}");

    // Update `expires` and `source_turns` via MCP `update`.
    let r_upd = ask(
        4,
        "tools/call",
        json!({
            "name": "update",
            "arguments": {
                "id": mcp_id,
                "expires": "48h",
                "source_turns": "1..8"
            }
        }),
    );
    assert!(r_upd.get("error").is_none(), "{r_upd}");
    drop(stdin);
    let _ = server.wait();

    let mut db = Mnemo::open(&brain, PW).unwrap();
    let m = db
        .get(&mnemo_engine::Ulid::from_string(&mcp_id).unwrap())
        .unwrap();
    assert_eq!(m.ttl_secs, Some(48 * 3_600));
    assert_eq!(
        m.metadata.get(MNEMO_META_SOURCE_THREAD),
        Some(&json!("antigravity:conv-1"))
    );
    assert_eq!(
        m.metadata.get(MNEMO_META_SOURCE_TURNS),
        Some(&json!("1..8"))
    );
    assert_eq!(m.metadata.get(MNEMO_META_LINKS), Some(&json!([mem_id])));
}

// ---------------------------------------------------------------------------
// 3. Safe near-duplicate detection & merge (`find_duplicates` + `mnemo dedupe`)
// ---------------------------------------------------------------------------

#[test]
fn dedupe_safety_guards_and_non_destructive_apply() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("dedupe.mnemo");

    let (dup_old, keep_new, keyed_keep, dup_of_keyed) = {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();

        // Pair A (SHOULD MERGE): two unkeyed facts, high cosine (>=0.99), high Jaccard (>=0.75),
        // identical identifiers/numbers, same visibility & agent.
        let mut a1 = Memory::new(
            "Use PostgreSQL 16 for the production database cluster",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        a1.created_at = 1_700_000_000;
        let a1_id = db.remember(a1).unwrap();

        let mut a2 = Memory::new(
            "Use PostgreSQL 16 for production database cluster.",
            MemoryType::Semantic,
            vec![0.999, 0.04, 0.0, 0.0],
        );
        a2.created_at = 1_700_000_500;
        let a2_id = db.remember(a2).unwrap();

        // Pair B (SHOULD MERGE with keyed record as survivor): keyed fact + older/newer unkeyed dup.
        let mut b_unkeyed = Memory::new(
            "Default backup retention keeps seven daily snapshots",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        b_unkeyed.created_at = 1_700_001_000;
        let b_unkeyed_id = db.remember(b_unkeyed).unwrap();

        let mut b_keyed = Memory::new(
            "Default backup retention keeps seven daily snapshots.",
            MemoryType::Semantic,
            vec![0.0, 0.999, 0.04, 0.0],
        );
        b_keyed.created_at = 1_700_000_200; // older than unkeyed, STILL must survive because keyed!
        let (b_keyed_id, _) = db
            .remember_keyed(b_keyed, "policy.backup-retention")
            .unwrap();

        // Guard 1 (MUST NOT MERGE): version difference `v0.21.0` vs `v0.22.0` even with cosine=1.0!
        let v1 = Memory::new(
            "Release v0.21.0 shipped encrypted sync foundations",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        );
        let v2 = Memory::new(
            "Release v0.22.0 shipped encrypted sync foundations",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        );
        db.remember(v1).unwrap();
        db.remember(v2).unwrap();

        // Guard 2 (MUST NOT MERGE): finding ID difference `RB-019.1` vs `RB-019.2` with cosine=1.0!
        let rb1 = Memory::new(
            "Verified finding RB-019.1 in the pager recovery path",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.0, 1.0],
        );
        let rb2 = Memory::new(
            "Verified finding RB-019.2 in the pager recovery path",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.0, 1.0],
        );
        db.remember(rb1).unwrap();
        db.remember(rb2).unwrap();

        // Guard 3 (MUST NOT MERGE): two distinct explicit keys with identical text and vector!
        let k1 = Memory::new(
            "Active build target is linux x86_64 musl",
            MemoryType::Semantic,
            vec![0.5, 0.5, 0.5, 0.5],
        );
        let k2 = Memory::new(
            "Active build target is linux x86_64 musl",
            MemoryType::Semantic,
            vec![0.5, 0.5, 0.5, 0.5],
        );
        db.remember_keyed(k1, "target.primary").unwrap();
        db.remember_keyed(k2, "target.secondary").unwrap();

        // Guard 4 (MUST NOT MERGE): distinct visibility scopes (`team` vs `private`).
        let mut vis_team = Memory::new(
            "Shared sprint retrospective notes for the engine team",
            MemoryType::Semantic,
            vec![0.7, 0.7, 0.0, 0.0],
        );
        vis_team
            .metadata
            .insert(MNEMO_META_VISIBILITY.into(), json!("team"));
        let mut vis_priv = Memory::new(
            "Shared sprint retrospective notes for the engine team",
            MemoryType::Semantic,
            vec![0.7, 0.7, 0.0, 0.0],
        );
        vis_priv
            .metadata
            .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
        db.remember(vis_team).unwrap();
        db.remember(vis_priv).unwrap();

        // Guard 5 (MUST NOT MERGE): low Jaccard (<0.55) despite cosine=1.0.
        let j1 = Memory::new(
            "Alpha bravo charlie delta echo foxtrot",
            MemoryType::Semantic,
            vec![0.0, 0.7, 0.7, 0.0],
        );
        let j2 = Memory::new(
            "Alpha bravo golf hotel india juliet",
            MemoryType::Semantic,
            vec![0.0, 0.7, 0.7, 0.0],
        );
        db.remember(j1).unwrap();
        db.remember(j2).unwrap();

        // Guard 6 (MUST NOT MERGE): low cosine (<0.94) despite Jaccard=1.0.
        let c1 = Memory::new(
            "Identical words with orthogonal embeddings",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        let c2 = Memory::new(
            "Identical words with orthogonal embeddings",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.7, 0.7],
        );
        db.remember(c1).unwrap();
        db.remember(c2).unwrap();

        // Guard 7 (RB-024.4): private duplicate pair must be HIDDEN by default
        // `mnemo dedupe` (`VisibilitySet::DEFAULT`), and only surfaced when
        // `--visibility private` or `--visibility all` is explicitly requested.
        let mut p1 = Memory::new(
            "Private duplicate secret note about staging token rotation",
            MemoryType::Semantic,
            vec![0.0, 0.0, 0.999, 0.044],
        );
        p1.metadata.insert(
            MNEMO_META_VISIBILITY.into(),
            Value::String("private".into()),
        );
        let mut p2 = Memory::new(
            "Private duplicate secret note about staging token rotation",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        );
        p2.metadata.insert(
            MNEMO_META_VISIBILITY.into(),
            Value::String("private".into()),
        );
        db.remember(p1).unwrap();
        db.remember(p2).unwrap();

        db.flush().unwrap();
        (a1_id, a2_id, b_keyed_id, b_unkeyed_id)
    };

    // Default CLI `mnemo dedupe` is strictly read-only dry-run (0 bytes changed)
    // and hides private pairs (`VisibilitySet::DEFAULT`).
    let before_bytes = std::fs::read(&p).unwrap();
    let o_dry = mnemo_cmd(
        dir.path(),
        &["dedupe", p.to_str().unwrap(), "--format", "json"],
    );
    assert!(
        o_dry.status.success(),
        "{}",
        String::from_utf8_lossy(&o_dry.stderr)
    );
    let after_dry_bytes = std::fs::read(&p).unwrap();
    assert_eq!(
        before_bytes, after_dry_bytes,
        "dry-run must not mutate file"
    );

    let dry_json: Value = serde_json::from_slice(&o_dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["count"], 2, "{dry_json}");
    let dry_str = String::from_utf8_lossy(&o_dry.stdout);
    assert!(
        !dry_str.contains("staging token rotation"),
        "default mnemo dedupe must not expose private previews: {dry_str}"
    );

    // Explicitly passing `--visibility private` surfaces the private pair.
    let o_priv = mnemo_cmd(
        dir.path(),
        &[
            "dedupe",
            p.to_str().unwrap(),
            "--visibility",
            "private",
            "--format",
            "json",
        ],
    );
    assert!(
        o_priv.status.success(),
        "{}",
        String::from_utf8_lossy(&o_priv.stderr)
    );
    let priv_json: Value = serde_json::from_slice(&o_priv.stdout).unwrap();
    assert_eq!(priv_json["count"], 1, "{priv_json}");
    let pairs = dry_json["pairs"].as_array().unwrap();
    let pair_ids: Vec<(&str, &str)> = pairs
        .iter()
        .map(|x| {
            (
                x["keep_id"].as_str().unwrap(),
                x["duplicate_id"].as_str().unwrap(),
            )
        })
        .collect();
    let k1_s = keep_new.to_string();
    let d1_s = dup_old.to_string();
    let k2_s = keyed_keep.to_string();
    let d2_s = dup_of_keyed.to_string();
    assert!(
        pair_ids.contains(&(k1_s.as_str(), d1_s.as_str())),
        "{pair_ids:?}"
    );
    assert!(
        pair_ids.contains(&(k2_s.as_str(), d2_s.as_str())),
        "{pair_ids:?}"
    );

    // Apply dedupe via CLI `--apply`.
    let o_apply = mnemo_cmd(
        dir.path(),
        &["dedupe", p.to_str().unwrap(), "--apply", "--format", "json"],
    );
    assert!(
        o_apply.status.success(),
        "{}",
        String::from_utf8_lossy(&o_apply.stderr)
    );
    let apply_json: Value = serde_json::from_slice(&o_apply.stdout).unwrap();
    assert_eq!(apply_json["dry_run"], false);
    assert_eq!(apply_json["applied"]["superseded"], 2, "{apply_json}");

    // Non-destructive: superseded duplicates are still readable with `_mnemo.superseded_by`!
    {
        let mut db = Mnemo::open(&p, PW).unwrap();
        let old1 = db.get(&dup_old).unwrap();
        assert_eq!(
            old1.metadata.get(MNEMO_META_SUPERSEDED_BY),
            Some(&json!(keep_new.to_string()))
        );
        let old2 = db.get(&dup_of_keyed).unwrap();
        assert_eq!(
            old2.metadata.get(MNEMO_META_SUPERSEDED_BY),
            Some(&json!(keyed_keep.to_string()))
        );
        // Second scan finds 0 remaining duplicate pairs.
        assert!(db
            .find_duplicates(&DedupeOptions::default())
            .unwrap()
            .is_empty());
    }
}

// ---------------------------------------------------------------------------
// 4. Essence resolved folding (default folded vs `--all` / MCP `include_resolved`)
// ---------------------------------------------------------------------------

#[test]
fn essence_render_folds_resolved_by_default_and_expands_with_all_and_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("essence_fold.mnemo");
    {
        let mut db = Mnemo::create(&p, PW, cfg()).unwrap();
        db.essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "Active v0.24.0 work",
            None,
        )
        .unwrap();
        let r1 = db
            .essence_add(
                EssenceScope::Project,
                EssenceSection::State,
                "Shipped v0.22.0",
                None,
            )
            .unwrap();
        let r2 = db
            .essence_add(
                EssenceScope::Project,
                EssenceSection::State,
                "Shipped v0.23.0",
                None,
            )
            .unwrap();
        let r3 = db
            .essence_add(
                EssenceScope::Project,
                EssenceSection::Open,
                "Old resolved question",
                None,
            )
            .unwrap();
        db.essence_resolve(&r1).unwrap();
        db.essence_resolve(&r2).unwrap();
        db.essence_resolve(&r3).unwrap();
        db.flush().unwrap();
    }

    // CLI default: resolved items folded into `- +N resolved (essence render --all)`.
    let o_def = mnemo_cmd(
        dir.path(),
        &["essence", "render", p.to_str().unwrap(), "--project"],
    );
    assert!(o_def.status.success());
    let def_out = String::from_utf8_lossy(&o_def.stdout);
    assert!(def_out.contains("Active v0.24.0 work"), "{def_out}");
    assert!(!def_out.contains("Shipped v0.22.0"), "{def_out}");
    assert!(!def_out.contains("Shipped v0.23.0"), "{def_out}");
    assert!(!def_out.contains("Old resolved question"), "{def_out}");
    assert!(
        def_out.contains("- +2 resolved (essence render --all)"),
        "{def_out}"
    );
    assert!(
        def_out.contains("- +1 resolved (essence render --all)"),
        "{def_out}"
    );

    // CLI `--all`: resolved items shown inline, no folded placeholder.
    let o_all = mnemo_cmd(
        dir.path(),
        &[
            "essence",
            "render",
            p.to_str().unwrap(),
            "--project",
            "--all",
        ],
    );
    assert!(o_all.status.success());
    let all_out = String::from_utf8_lossy(&o_all.stdout);
    assert!(all_out.contains("Shipped v0.22.0"), "{all_out}");
    assert!(all_out.contains("Shipped v0.23.0"), "{all_out}");
    assert!(all_out.contains("Old resolved question"), "{all_out}");
    assert!(
        !all_out.contains("resolved (essence render --all)"),
        "{all_out}"
    );

    // MCP `essence` `render`: default folded, `include_resolved: true` expanded.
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
    let r_def = ask(
        2,
        "tools/call",
        json!({"name": "essence", "arguments": {"op": "render", "project": true}}),
    );
    let mcp_def = r_def["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        mcp_def.contains("- +2 resolved (essence render --all)"),
        "{mcp_def}"
    );
    assert!(!mcp_def.contains("Shipped v0.22.0"), "{mcp_def}");

    let r_all = ask(
        3,
        "tools/call",
        json!({
            "name": "essence",
            "arguments": {"op": "render", "project": true, "include_resolved": true}
        }),
    );
    let mcp_all = r_all["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_all.contains("Shipped v0.22.0"), "{mcp_all}");
    assert!(mcp_all.contains("Old resolved question"), "{mcp_all}");
    drop(stdin);
    let _ = server.wait();
}

/// RB-024.1: compacting legacy unfolded marker turns must stamp the modified
/// survivor's HLC/hlc_prev/ver, emit turn tombstones for absorbed turns so
/// merge/sync with an uncompacted peer neither resurrects them nor conflicts,
/// and never double-count steps on repeated compaction.
#[test]
fn rb024_1_compact_fold_stamps_crdt_emits_tombstones_and_dedups_repeat_fold() {
    use mnemo_engine::{MergeOptions, MergeSecret, MNEMO_META_HLC, MNEMO_META_HLC_PREV};

    let dir = tempfile::tempdir().unwrap();
    let replica_a = dir.path().join("a.mnemo");
    let replica_b = dir.path().join("b.mnemo");
    let merged_ab = dir.path().join("merged_ab.mnemo");
    let merged_ba = dir.path().join("merged_ba.mnemo");

    let real_vec = vec![0.6f32, 0.8, 0.0, 0.0];
    let (pre_hlc, pre_ver) = {
        let mut db = Mnemo::create(&replica_a, PW, cfg()).unwrap();
        db.ingest_thread_with_vectors(
            "th-sync",
            &[ThreadTurn {
                turn_id: "t0".into(),
                role: "user".into(),
                content: "Check CRDT folding".into(),
                timestamp: Some(1_700_000_000),
            }],
            std::slice::from_ref(&real_vec),
        )
        .unwrap();
        for (seq, (tid, body)) in [
            ("t1", "[thinking]"),
            ("t2", "[tool_use name=read_file]"),
            ("t3", "[tool_use name=read_file]"),
        ]
        .into_iter()
        .enumerate()
        {
            db.ingest_thread_with_vectors(
                "th-sync",
                &[ThreadTurn {
                    turn_id: tid.into(),
                    role: "assistant".into(),
                    content: body.into(),
                    timestamp: Some(1_700_000_001 + seq as i64),
                }],
                &[],
            )
            .unwrap();
        }
        db.flush().unwrap();
        let exported = db.thread_export("th-sync").unwrap();
        let hlc = exported[0]
            .metadata
            .get(MNEMO_META_HLC)
            .and_then(Value::as_u64)
            .unwrap();
        let ver = exported[0]
            .metadata
            .get("_mnemo.ver")
            .and_then(Value::as_u64)
            .unwrap();
        (hlc, ver)
    };

    // Clone uncompacted replica A -> replica B.
    std::fs::copy(&replica_a, &replica_b).unwrap();

    // Compact replica A.
    let rep = Mnemo::compact_file(replica_a.to_str().unwrap(), PW).unwrap();
    assert_eq!(rep.folded_marker_turns, 3, "{rep:?}");

    // Verify CRDT stamping on survivor + turn tombstones emitted.
    {
        let mut db = Mnemo::open(&replica_a, PW).unwrap();
        let turns = db.thread_export("th-sync").unwrap();
        assert_eq!(turns.len(), 1);
        let post_hlc = turns[0]
            .metadata
            .get(MNEMO_META_HLC)
            .and_then(Value::as_u64)
            .unwrap();
        let post_ver = turns[0]
            .metadata
            .get("_mnemo.ver")
            .and_then(Value::as_u64)
            .unwrap();
        assert!(
            post_hlc > pre_hlc,
            "survivor HLC must advance: {post_hlc} <= {pre_hlc}"
        );
        assert_ne!(post_ver, pre_ver, "survivor _mnemo.ver must recompute");
        let prev = turns[0]
            .metadata
            .get(MNEMO_META_HLC_PREV)
            .and_then(Value::as_array)
            .expect("survivor must record pre-fold (hlc, ver) in _mnemo.hlc_prev");
        assert!(
            prev.iter().any(|pair| {
                pair.as_array().is_some_and(|a| {
                    a.len() == 2 && a[0].as_u64() == Some(pre_hlc) && a[1].as_u64() == Some(pre_ver)
                })
            }),
            "pre-fold ({pre_hlc}, {pre_ver}) missing from hlc_prev: {prev:?}"
        );

        let tombstones: Vec<_> = db
            .memories()
            .unwrap()
            .into_iter()
            .filter(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("tombstone"))
            .collect();
        assert_eq!(
            tombstones.len(),
            3,
            "expected 3 turn tombstones for absorbed turns"
        );
    }

    // Merge compacted A with uncompacted B in BOTH orders: zero conflicts,
    // zero resurrected marker turns, folded summary survives deterministically.
    let opts = MergeOptions::default();
    for (left, right, out) in [
        (&replica_a, &replica_b, &merged_ab),
        (&replica_b, &replica_a, &merged_ba),
    ] {
        let mr = Mnemo::merge_files(
            left,
            MergeSecret::Passphrase(PW),
            right,
            MergeSecret::Passphrase(PW),
            out,
            &opts,
        )
        .unwrap();
        assert!(mr.conflicts.is_empty(), "unexpected merge conflict: {mr:?}");

        let mut db = Mnemo::open(out, PW).unwrap();
        let turns = db.thread_export("th-sync").unwrap();
        assert_eq!(turns.len(), 1, "absorbed turns resurrected on merge!");
        assert!(
            turns[0]
                .content
                .contains("[folded 3 tool steps: read_file x2, thinking x1]"),
            "{}",
            turns[0].content
        );
    }

    // Re-compacting merged output is a no-op (no double-counting).
    let rep2 = Mnemo::compact_file(merged_ab.to_str().unwrap(), PW).unwrap();
    assert_eq!(rep2.folded_marker_turns, 0, "{rep2:?}");
    let mut db = Mnemo::open(&merged_ab, PW).unwrap();
    let turns = db.thread_export("th-sync").unwrap();
    assert_eq!(turns.len(), 1);
    assert!(
        turns[0]
            .content
            .contains("[folded 3 tool steps: read_file x2, thinking x1]"),
        "{}",
        turns[0].content
    );
}
