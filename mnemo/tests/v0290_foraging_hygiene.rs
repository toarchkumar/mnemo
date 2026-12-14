//! v0.29.0 PR 1 (`v0290-1`): integration tests for `thread_search --context`,
//! historical-only `Superseded` framing in `why` / `brief`, and pure zero-IO
//! `local_repo_file_ref()` stale hygiene (`spec.v0290 rev 2`, `REV-037.1`, `REV-038.1`).

use std::io::Write;
use std::process::{Command, Stdio};

use mnemo_engine::{
    local_repo_file_ref, BriefOptions, ConfirmOpts, EpistemicState, Memory, MemoryType, Mnemo,
    MnemoConfig, PolicyMode, PrivacyPolicy, ThreadSearchRequest, ThreadTurn, WhyOptions,
    MNEMO_META_REFS, MNEMO_META_VISIBILITY, THREAD_CONTEXT_SNIPPET_MAX_BYTES,
};
use serde_json::{json, Value};

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn temp_db() -> (tempfile::TempDir, std::path::PathBuf, Mnemo) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v0290.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: mnemo_engine::KdfParams::fast(),
        ..MnemoConfig::default()
    };
    let db = Mnemo::create(&path, "pw-v0290", cfg).unwrap();
    (dir, path, db)
}

fn turn(id: &str, role: &str, content: &str, ts: i64) -> ThreadTurn {
    ThreadTurn {
        turn_id: id.into(),
        role: role.into(),
        content: content.into(),
        timestamp: Some(ts),
    }
}

fn mcp_roundtrip(db_path: &std::path::Path, reqs: &[Value]) -> Vec<Value> {
    let mut child = Command::new(mnemo_bin())
        .args(["serve", "--mcp", db_path.to_str().unwrap()])
        .env("MNEMO_PASSPHRASE", "pw-v0290")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for r in reqs {
            writeln!(stdin, "{}", serde_json::to_string(r).unwrap()).unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "mcp stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

// =========================================================================
// 1. thread_search --context <N> / context_turns (REV-037.1, REV-038.1)
// =========================================================================

#[test]
fn thread_search_context_safety_isolation_redaction_budget_and_surfaces() {
    let (_dir, path, mut db) = temp_db();
    let now = now_secs();
    let fake_ssn = "123-45-6789";
    let fake_tok = format!("{}{}", "ghp_", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789");

    // Thread A: seq 0..=4 where seq 1 is UTF-8 >200B + secret + SSN, seq 2 is marker-only,
    // seq 3 will be marked private, seq 4 is the matched hit.
    let long_utf8 = format!(
        "Previous context with SSN {fake_ssn} and token {fake_tok} and multi-byte café 日本語 🚀 {}",
        "αβγδεζηθ ".repeat(35)
    );
    let turns_a = vec![
        turn(
            "a0",
            "user",
            "Thread A root topic: PostgreSQL failover architecture.",
            now - 500,
        ),
        turn("a1", "assistant", &long_utf8, now - 400),
        turn("a2", "tool", "[tool_result ok, 42 bytes]", now - 300),
        turn(
            "a3",
            "user",
            "PRIVATE SECRET TURN MUST NEVER APPEAR IN CONTEXT",
            now - 200,
        ),
        turn(
            "a4",
            "assistant",
            "Confirmed: switchover uses pg_rewind_canary_771.",
            now - 100,
        ),
    ];
    // 4 vectors for the 4 non-marker turns (a2 is marker-only and skipped by embedder).
    let vecs_a = vec![vec![1.0, 0.0, 0.0, 0.0]; 4];
    db.ingest_thread_with_vectors("th-alpha", &turns_a, &vecs_a)
        .unwrap();

    // Mark a3 as private (a2 is already marker-only via `[tool_result ok, 42 bytes]`).
    let exported = db.thread_export("th-alpha").unwrap();
    for m in exported {
        if m.metadata.get("_mnemo.turn_id").and_then(Value::as_str) == Some("a3") {
            let mut ck = serde_json::Map::new();
            ck.insert(
                MNEMO_META_VISIBILITY.into(),
                Value::String("private".into()),
            );
            let patch = mnemo_engine::MemoryPatch {
                caller_keys: Some(ck),
                ..Default::default()
            };
            db.update(&m.id, patch).unwrap();
        }
    }

    // Thread B: seq 0 is a match with NO preceding turns (must NEVER pull from Thread A!),
    // seq 1 is an expired turn, seq 2 is another match for primary-hit budget priority test.
    let turns_b = vec![
        turn(
            "b0",
            "user",
            "Thread B first turn mentioning pg_rewind_canary_771 directly.",
            now - 90,
        ),
        turn(
            "b1",
            "assistant",
            "EXPIRED TURN MUST BE SKIPPED BY CONTEXT",
            now - 80,
        ),
        turn(
            "b2",
            "user",
            "Second match in Thread B for pg_rewind_canary_771 budget test.",
            now - 70,
        ),
    ];
    let vecs_b = vec![vec![0.0, 1.0, 0.0, 0.0]; turns_b.len()];
    db.ingest_thread_with_vectors("th-beta", &turns_b, &vecs_b)
        .unwrap();

    // Expire b1 (`expires_at` in the past).
    let exp_b = db.thread_export("th-beta").unwrap();
    for m in exp_b {
        if m.metadata.get("_mnemo.turn_id").and_then(Value::as_str) == Some("b1") {
            let patch = mnemo_engine::MemoryPatch {
                ttl_secs: Some(Some(-60)),
                ..Default::default()
            };
            db.update(&m.id, patch).unwrap();
        }
    }

    // Activate policy.privacy PII redaction AFTER ingest so pre-policy turns test read-time redaction.
    db.set_policy(PrivacyPolicy {
        pii: PolicyMode::Reject,
        secrets: PolicyMode::Reject,
        ..Default::default()
    })
    .unwrap();
    db.flush().unwrap();

    // 1. context_turns > 3 rejected cleanly.
    assert!(db
        .thread_search(&ThreadSearchRequest::new("pg_rewind_canary_771").context_turns(4))
        .is_err());

    // 2. context_turns == 0 produces byte-identical JSON with NO `preceding_context` key.
    let hits_zero = db
        .thread_search(&ThreadSearchRequest::new("pg_rewind_canary_771"))
        .unwrap();
    assert_eq!(hits_zero.len(), 3);
    let json_zero = serde_json::to_string(&hits_zero).unwrap();
    assert!(
        !json_zero.contains("preceding_context"),
        "context_turns=0 JSON must omit preceding_context: {json_zero}"
    );

    // 3. context_turns == 2 on th-alpha:
    //    - Skips a3 (private) and a2 (marker-only), returning a0 then a1 (chronological!).
    //    - Redacts BOTH fake_tok (sanitize_for_share) and fake_ssn (active policy.privacy).
    //    - Truncates a1 UTF-8 safely to <= 200 bytes ending with "...".
    let hits_alpha = db
        .thread_search(
            &ThreadSearchRequest::new("pg_rewind_canary_771")
                .thread("th-alpha")
                .context_turns(2),
        )
        .unwrap();
    assert_eq!(hits_alpha.len(), 1);
    let ctx = &hits_alpha[0].preceding_context;
    assert_eq!(ctx.len(), 2, "expected a0 and a1, got: {ctx:?}");
    assert_eq!(ctx[0].seq, 0);
    assert_eq!(ctx[0].role, "user");
    assert!(ctx[0].content.contains("PostgreSQL failover"));
    assert_eq!(ctx[1].seq, 1);
    assert_eq!(ctx[1].role, "assistant");
    assert!(
        ctx[1].content.len() <= THREAD_CONTEXT_SNIPPET_MAX_BYTES,
        "context snippet exceeded 200B: {}",
        ctx[1].content.len()
    );
    assert!(ctx[1].content.ends_with("..."));
    assert!(!ctx[1].content.contains(fake_ssn), "raw SSN leaked!");
    assert!(!ctx[1].content.contains(&fake_tok), "raw token leaked!");
    assert!(ctx[1].content.contains("[redacted:"));
    for c in ctx {
        assert!(!c.content.contains("PRIVATE SECRET"));
        assert!(!c.content.contains("tool_result"));
    }

    // 3b. RB-029.1 regression: querying turn a1 directly MUST enforce identical
    //     read-time redaction on primary `hit.snippet` (redacting BOTH `fake_ssn`
    //     and `fake_tok` while preserving non-secret matched text).
    let hits_a1 = db
        .thread_search(&ThreadSearchRequest::new("Previous context").thread("th-alpha"))
        .unwrap();
    assert_eq!(hits_a1.len(), 1);
    assert_eq!(hits_a1[0].turn_id, "a1");
    assert!(
        hits_a1[0].snippet.contains("Previous context"),
        "non-secret match must remain intact: {}",
        hits_a1[0].snippet
    );
    assert!(
        !hits_a1[0].snippet.contains(fake_ssn),
        "RB-029.1: raw SSN leaked in primary hit.snippet: {}",
        hits_a1[0].snippet
    );
    assert!(
        !hits_a1[0].snippet.contains(&fake_tok),
        "RB-029.1: raw token leaked in primary hit.snippet: {}",
        hits_a1[0].snippet
    );
    assert!(
        hits_a1[0].snippet.contains("[redacted:"),
        "RB-029.1: primary hit.snippet should contain redaction marker: {}",
        hits_a1[0].snippet
    );

    // 4. Same-thread isolation + skipping expired turn on th-beta:
    //    - b0 (seq 0) MUST have empty preceding_context (never bleeds from th-alpha!).
    //    - b2 (seq 2) MUST skip expired b1 and return b0 (seq 0).
    let hits_beta = db
        .thread_search(
            &ThreadSearchRequest::new("pg_rewind_canary_771")
                .thread("th-beta")
                .context_turns(2),
        )
        .unwrap();
    assert_eq!(hits_beta.len(), 2);
    let hit_b0 = hits_beta.iter().find(|h| h.turn_seq == 0).unwrap();
    let hit_b2 = hits_beta.iter().find(|h| h.turn_seq == 2).unwrap();
    assert!(
        hit_b0.preceding_context.is_empty(),
        "seq 0 hit must never bleed context from another thread: {:?}",
        hit_b0.preceding_context
    );
    assert_eq!(hit_b2.preceding_context.len(), 1);
    assert_eq!(hit_b2.preceding_context[0].seq, 0);
    assert!(!hit_b2.preceding_context[0].content.contains("EXPIRED TURN"));

    // 5. max_bytes budget priority: compute exact primary-hit byte cost of all 3 hits,
    //    then set max_bytes to primary_cost + 10 so ALL 3 primary hits survive and
    //    context snippets are omitted rather than dropping any primary hit!
    let primary_bytes: usize = hits_zero
        .iter()
        .map(|h| h.thread_id.len() + h.role.len() + h.snippet.len() + 32)
        .sum();
    let tight_hits = db
        .thread_search(
            &ThreadSearchRequest::new("pg_rewind_canary_771")
                .max_bytes(primary_bytes + 10)
                .context_turns(3),
        )
        .unwrap();
    assert_eq!(
        tight_hits.len(),
        3,
        "context must NEVER displace any primary matched hit"
    );
    let total_ctx_count: usize = tight_hits.iter().map(|h| h.preceding_context.len()).sum();
    assert_eq!(
        total_ctx_count, 0,
        "tight budget should omit context rather than exceed max_bytes"
    );
    drop(db);

    // 6. CLI parity: table + json + context=0 byte-identical + context=4 rejected.
    let cli_json_0 = Command::new(mnemo_bin())
        .args([
            "thread",
            "search",
            path.to_str().unwrap(),
            "--query",
            "pg_rewind_canary_771",
            "--format",
            "json",
        ])
        .env("MNEMO_PASSPHRASE", "pw-v0290")
        .output()
        .unwrap();
    assert!(cli_json_0.status.success());
    assert!(!String::from_utf8_lossy(&cli_json_0.stdout).contains("preceding_context"));

    let cli_table_2 = Command::new(mnemo_bin())
        .args([
            "thread",
            "search",
            path.to_str().unwrap(),
            "--query",
            "pg_rewind_canary_771",
            "--thread",
            "th-alpha",
            "--context",
            "2",
        ])
        .env("MNEMO_PASSPHRASE", "pw-v0290")
        .output()
        .unwrap();
    assert!(cli_table_2.status.success());
    let table_out = String::from_utf8_lossy(&cli_table_2.stdout);
    assert!(table_out.contains("context #0 [user]:"));
    assert!(table_out.contains("context #1 [assistant]:"));
    assert!(!table_out.contains(fake_ssn));

    let cli_bad = Command::new(mnemo_bin())
        .args([
            "thread",
            "search",
            path.to_str().unwrap(),
            "--query",
            "pg_rewind_canary_771",
            "--context",
            "4",
        ])
        .env("MNEMO_PASSPHRASE", "pw-v0290")
        .output()
        .unwrap();
    assert!(!cli_bad.status.success());

    // 7. MCP parity: context_turns=0, context_turns=2, context_turns=4 error.
    let responses = mcp_roundtrip(
        &path,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"thread_search","arguments":{"query":"pg_rewind_canary_771","thread":"th-alpha","context_turns":0}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"thread_search","arguments":{"query":"pg_rewind_canary_771","thread":"th-alpha","context_turns":2}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"thread_search","arguments":{"query":"pg_rewind_canary_771","context_turns":4}}}),
        ],
    );
    let r2_text = responses[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(!r2_text.contains("preceding_context"));
    let r3_text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let r3_hits: Value = serde_json::from_str(r3_text).unwrap();
    assert_eq!(r3_hits[0]["preceding_context"].as_array().unwrap().len(), 2);
    assert!(!r3_text.contains(fake_ssn));
    assert!(
        responses[3].get("error").is_some(),
        "MCP context_turns=4 must return INVALID_PARAMS error: {:?}",
        responses[3]
    );
}

// =========================================================================
// 2. Unmistakable historical-only Superseded framing in why & brief
// =========================================================================

#[test]
fn why_and_brief_historical_only_superseded_framing_preserves_json_and_compact_badges() {
    // EpistemicState JSON label & compact badge stay unchanged for inspect/render/JSON compat.
    let sup = EpistemicState::Superseded {
        by: Some("01NEXT".into()),
    };
    assert_eq!(sup.label(), "superseded");
    assert_eq!(sup.badge(), "[Superseded]");

    let (_dir, _path, mut db) = temp_db();

    // Remember v1, confirm, then supersede with v2 and confirm.
    let mut m1 = Memory::new(
        "Old retention limit was 7 days.",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/retention.rs"]));
    let (id1, _) = db.remember_keyed(m1, "decision.retention").unwrap();
    db.confirm_memory(&id1.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    let mut m2 = Memory::new(
        "Current retention limit is 30 days.",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    m2.metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/retention.rs"]));
    let (id2, _) = db.remember_keyed(m2, "decision.retention").unwrap();
    db.confirm_memory(&id2.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    // WhyReport: JSON keeps `epistemic == "superseded"` and `badge == "[Superseded]"`,
    // while `render_text` and `render_mcp` frame it unmistakably as historical-only below active Facts.
    let why = db.why(&WhyOptions::new("decision.retention")).unwrap();
    assert_eq!(why.facts.len(), 1);
    assert_eq!(why.history.len(), 1);
    assert_eq!(why.history[0].epistemic.label(), "superseded");
    assert_eq!(why.history[0].badge, "[Superseded]");

    let (why_txt, _) = why.render_text(4096);
    let facts_pos = why_txt.find("Confirmed Facts:").unwrap();
    let hist_hdr = "History (Superseded / Stale -- historical only, do not use as current):";
    let hist_pos = why_txt
        .find(hist_hdr)
        .expect("missing historical-only section header in why");
    assert!(
        facts_pos < hist_pos,
        "active Confirmed Facts must appear above Superseded History"
    );
    assert!(why_txt[hist_pos..].contains("[Superseded -- historical only, not current]"));

    let (why_mcp, _) = why.render_mcp(4096);
    assert!(why_mcp.contains(hist_hdr));
    assert!(why_mcp.contains("[Superseded -- historical only, not current]"));

    // BriefReport: `render_markdown` and `render_mcp` use the same unmistakable historical-only framing.
    let brief = db.brief(&BriefOptions::default()).unwrap();
    assert_eq!(brief.facts.len(), 1);
    assert_eq!(brief.superseded_or_stale.len(), 1);
    assert_eq!(brief.superseded_or_stale[0].epistemic.label(), "superseded");
    assert_eq!(brief.superseded_or_stale[0].badge, "[Superseded]");

    let (brief_md, _) = brief.render_markdown(4096);
    let dec_pos = brief_md.find("## Confirmed Decisions").unwrap();
    let brief_hist_hdr =
        "## History (Superseded / Stale -- historical only, do not use as current)";
    let brief_hist_pos = brief_md
        .find(brief_hist_hdr)
        .expect("missing historical-only section header in brief");
    assert!(dec_pos < brief_hist_pos);
    assert!(brief_md[brief_hist_pos..].contains("[Superseded -- historical only, not current]"));

    let (brief_mcp, _) = brief.render_mcp(4096);
    assert!(brief_mcp.contains(brief_hist_hdr));
    assert!(brief_mcp.contains("[Superseded -- historical only, not current]"));
}

// =========================================================================
// 3. Pure zero-IO local_repo_file_ref() stale hygiene matrix (REV-038.1)
// =========================================================================

#[test]
fn local_repo_file_ref_matrix_and_zero_false_stale_warnings() {
    // Accepted local repo file refs:
    let accepted = [
        ("Dockerfile", "Dockerfile"),
        ("Dockerfile:10", "Dockerfile"),
        ("Makefile", "Makefile"),
        ("GNUmakefile", "GNUmakefile"),
        ("Justfile", "Justfile"),
        ("Rakefile", "Rakefile"),
        ("Gemfile", "Gemfile"),
        ("Podfile", "Podfile"),
        ("Procfile", "Procfile"),
        ("Brewfile", "Brewfile"),
        ("Vagrantfile", "Vagrantfile"),
        ("LICENSE", "LICENSE"),
        ("NOTICE", "NOTICE"),
        ("CHANGELOG", "CHANGELOG"),
        ("README", "README"),
        ("AUTHORS", "AUTHORS"),
        ("CODEOWNERS", "CODEOWNERS"),
        ("WORKSPACE", "WORKSPACE"),
        ("BUILD", "BUILD"),
        (".gitignore", ".gitignore"),
        (".mnemoignore", ".mnemoignore"),
        (".env", ".env"),
        (".editorconfig", ".editorconfig"),
        ("README.md", "README.md"),
        ("Cargo.toml:12", "Cargo.toml"),
        ("Cargo.toml:12-20", "Cargo.toml"),
        ("file:missing", "missing"),
        ("src/missing.rs", "src/missing.rs"),
    ];
    for (raw, expected) in accepted {
        assert_eq!(
            local_repo_file_ref(raw),
            Some(expected),
            "expected local_repo_file_ref({raw:?}) == Some({expected:?})"
        );
    }

    // Rejected non-file refs (task slugs, finding IDs, brain-key namespaces, schemes):
    let rejected = [
        "v0260-6",
        "rev-038",
        "RB-026.1",
        "REV-034.1",
        "RB-028.1:12",
        "spec.v0280",
        "decision.foo",
        "status.v0280-shipped",
        "report.v0280-1",
        "fact.lease-owner",
        "policy.privacy",
        "git:781755c",
        "pr:266",
        "https://emnemo.com",
        "/abs/path.rs",
        "../escape.rs",
    ];
    for raw in rejected {
        assert_eq!(
            local_repo_file_ref(raw),
            None,
            "expected local_repo_file_ref({raw:?}) == None"
        );
    }

    // Integration with stale_records: bare task/finding/brain-key refs MUST NOT
    // produce false missing-file warnings, while `src/missing.rs` and `file:missing` DO.
    let (dir, _path, mut db) = temp_db();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    let mut m_clean = Memory::new(
        "Fact referencing task, finding, and spec keys only.",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m_clean.metadata.insert(
        MNEMO_META_REFS.into(),
        json!([
            "v0260-6",
            "RB-026.1",
            "REV-034.1",
            "spec.v0280",
            "decision.foo"
        ]),
    );
    db.remember_keyed(m_clean, "fact.clean-refs").unwrap();

    let mut m_missing = Memory::new(
        "Fact referencing real missing files.",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    m_missing.metadata.insert(
        MNEMO_META_REFS.into(),
        json!(["src/missing.rs", "file:missing"]),
    );
    let (missing_id, _) = db.remember_keyed(m_missing, "fact.missing-files").unwrap();

    let stale = db.stale_refs(dir.path()).unwrap();
    assert_eq!(
        stale.len(),
        2,
        "expected 2 stale entries (src/missing.rs and file:missing) only for fact.missing-files: {stale:?}"
    );
    assert!(stale.iter().all(|s| s.id == missing_id));
}
