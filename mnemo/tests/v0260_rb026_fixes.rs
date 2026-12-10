//! v0.26.0 READY audit fix round 1 (`v0260-4f`, `RB-026.1..5`) regression tests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use mnemo_engine::{
    guide, AttachSpec, BrainSet, ConfirmOpts, Embedder, EmbedderIdentity, EssenceScope,
    EssenceSection, FindingSpec, KdfParams, Memory, MemoryPatch, MemoryType, Mnemo, MnemoConfig,
    Scope, SharedOptions, TaskSpec, ThreadTurn, WhyOptions, WriteOutcome, MNEMO_META_CONFIRMED_AT,
    MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA, MNEMO_META_EPISTEMIC, MNEMO_META_HLC,
    MNEMO_META_REFS, MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};

const PW: &str = "rb026-regression-pw";

fn fast_cfg(dims: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions: dims,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

struct DummyEmb;
impl Embedder for DummyEmb {
    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
    }
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "dummy-4d".into(),
            dimensions: 4,
            normalize: true,
            query_convention: String::new(),
        }
    }
}

fn git_cmd(repo: &Path, home: &Path, args: &[&str], extra_env: &[(&str, &str)]) {
    let mut c = Command::new("git");
    c.args(args)
        .current_dir(repo)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    for (k, v) in extra_env {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn rb026_1_confirm_idempotency_guards_and_atomic_commit() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    git_cmd(&repo, &home, &["init", "-q"], &[]);

    let brain = repo.join("brain.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.set_author(Some("alice".into()));
    db.set_embedder(Box::new(DummyEmb)).unwrap();

    // 1) Raw metadata cannot forge `_mnemo.confirmed_via` or `_mnemo.confirmed_at`.
    let mut forged = Memory::new("forged", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]);
    forged
        .metadata
        .insert(MNEMO_META_CONFIRMED_VIA.into(), json!("inspect"));
    assert!(
        db.remember(forged.clone()).is_err(),
        "remember must refuse forged _mnemo.confirmed_via"
    );
    assert!(
        db.remember_keyed(forged, "decision.forged").is_err(),
        "remember_keyed must refuse forged _mnemo.confirmed_via"
    );

    // 2) Keyed `--confirm` idempotency: repeat write after >=1s returns Unchanged
    //    and preserves historical `_mnemo.confirmed_at` / `by` / `via`.
    let mut m1 = Memory::new(
        "Use AES-256-GCM per page.",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m1.metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("fact"));
    m1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/crypto.rs"]));
    let (id1, out1) = db.remember_keyed(m1.clone(), "decision.crypto").unwrap();
    assert_eq!(out1, WriteOutcome::Added);
    let c1 = db
        .confirm_memory(&id1.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();
    let orig_confirmed_at = c1.metadata[MNEMO_META_CONFIRMED_AT].as_i64().unwrap();
    let orig_hlc = c1.metadata.get(MNEMO_META_HLC).cloned();

    std::thread::sleep(Duration::from_millis(1100));

    // Re-issue identical keyed write -> Unchanged (no supersession).
    let (id2, out2) = db.remember_keyed(m1, "decision.crypto").unwrap();
    assert_eq!(id2, id1);
    assert_eq!(out2, WriteOutcome::Unchanged);

    // Re-confirming an already-confirmed record with no new refs -> strict no-op!
    let c2 = db
        .confirm_memory(&id1.to_string(), ConfirmOpts::via("mcp").by("bob"))
        .unwrap();
    assert_eq!(
        c2.metadata[MNEMO_META_CONFIRMED_AT].as_i64().unwrap(),
        orig_confirmed_at,
        "re-confirm must preserve historical confirmed_at"
    );
    assert_eq!(c2.metadata[MNEMO_META_CONFIRMED_BY], json!("alice"));
    assert_eq!(c2.metadata[MNEMO_META_CONFIRMED_VIA], json!("cli"));
    assert_eq!(
        c2.metadata.get(MNEMO_META_HLC),
        orig_hlc.as_ref(),
        "idempotent re-confirm must not advance HLC"
    );

    // Historical `why --as-of` between T1 and T3 still sees `[Fact]`.
    let rep_as_of = db
        .why(&WhyOptions::new("src/crypto.rs").as_of(orig_confirmed_at))
        .unwrap();
    assert_eq!(rep_as_of.status, "known");
    assert_eq!(rep_as_of.facts.len(), 1);

    // Attaching a NEW ref to an already-confirmed record preserves original confirmed_at/by/via.
    let c3 = db
        .confirm_memory(
            &id1.to_string(),
            ConfirmOpts::via("mcp")
                .by("bob")
                .refs(vec!["src/crypto2.rs".into()]),
        )
        .unwrap();
    assert_eq!(
        c3.metadata[MNEMO_META_CONFIRMED_AT].as_i64().unwrap(),
        orig_confirmed_at
    );
    assert_eq!(c3.metadata[MNEMO_META_CONFIRMED_BY], json!("alice"));
    assert_eq!(c3.metadata[MNEMO_META_CONFIRMED_VIA], json!("cli"));
    assert!(c3.metadata[MNEMO_META_REFS]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "src/crypto2.rs"));

    // 3) `Mnemo::update` refuses epistemic writes on tasks, turns, essence, and superseded records.
    let (task, _) = db.task_add(&TaskSpec::new("A task")).unwrap();
    let ess_id = db
        .essence_add(
            EssenceScope::Project,
            EssenceSection::Open,
            "An open item",
            None,
        )
        .unwrap();
    db.ingest_thread(
        "t1",
        &[ThreadTurn {
            turn_id: "u1".into(),
            role: "user".into(),
            content: "hello".into(),
            timestamp: None,
        }],
    )
    .unwrap();
    let turn_id = db
        .memories()
        .unwrap()
        .into_iter()
        .find(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("turn"))
        .unwrap()
        .id;

    // Supersede a keyed fact so we also test superseded refusal.
    let (old_id, _) = db
        .remember_keyed(
            Memory::new("old v1", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
            "decision.sup",
        )
        .unwrap();
    let (_new_id, _) = db
        .remember_keyed(
            Memory::new("new v2", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
            "decision.sup",
        )
        .unwrap();

    for bad_id in [task.id, ess_id, turn_id, old_id] {
        let mut p = MemoryPatch::default();
        let mut ck = serde_json::Map::new();
        ck.insert(MNEMO_META_EPISTEMIC.into(), json!("fact"));
        p.caller_keys = Some(ck);
        assert!(
            db.update(&bad_id, p).is_err(),
            "update with _mnemo.epistemic must refuse non-fact/superseded {bad_id}"
        );
    }

    // Also refuse forged `_mnemo.confirmed_via` in `update` metadata.
    let mut forged_patch = MemoryPatch::default();
    let mut bad_meta = serde_json::Map::new();
    bad_meta.insert(MNEMO_META_CONFIRMED_VIA.into(), json!("inspect"));
    forged_patch.metadata = Some(bad_meta);
    assert!(db.update(&id1, forged_patch).is_err());

    // 4) Atomic `confirm_from_commit`: 1 valid + 1 missing trailer mutates 0 records!
    let (valid_id, _) = db
        .remember_keyed(
            Memory::new(
                "Unconfirmed candidate",
                MemoryType::Semantic,
                vec![1.0, 0.0, 0.0, 0.0],
            ),
            "decision.atomic-valid",
        )
        .unwrap();
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git_cmd(&repo, &home, &["add", "a.txt"], &[]);
    git_cmd(
        &repo,
        &home,
        &[
            "commit",
            "-q",
            "-m",
            "feat: atomic trailer test\n\nMnemo-Ref: decision.atomic-valid\nMnemo-Ref: decision.does-not-exist",
        ],
        &[],
    );
    assert!(
        db.confirm_from_commit(&repo, "HEAD", Some("alice"))
            .is_err(),
        "commit with missing second trailer must error"
    );
    let after_err = db.get(&valid_id).unwrap();
    assert!(
        !after_err.metadata.contains_key(MNEMO_META_CONFIRMED_AT),
        "first valid trailer must NOT have been mutated when second trailer failed!"
    );

    db.close().unwrap();
}

#[test]
fn rb026_2_why_bare_path_unknown_calibrated_bm25_between_and_keyslot() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("why.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.set_author(Some("alice".into()));

    // Anchored fact on `src/auth/mod.rs`.
    let mut m_auth = Memory::new(
        "Use constant-time HMAC verification in src/auth/mod.rs.",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m_auth
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/auth/mod.rs"]));
    let (id_auth, _) = db.remember_keyed(m_auth, "decision.auth-hmac").unwrap();
    db.confirm_memory(&id_auth.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    // 1) Bare unanchored sibling path `src/auth/new_file.rs` MUST return `[Unknown]`.
    let rep_unanchored = db.why(&WhyOptions::new("src/auth/new_file.rs")).unwrap();
    assert_eq!(rep_unanchored.status, "unknown");
    assert_eq!(rep_unanchored.status_badge, "[Unknown]");
    assert!(rep_unanchored.facts.is_empty());

    // 2) Embedderless weak 1-token match MUST return `[Unknown]` (CalibratedFallback, not PerBrainMax=1.0).
    let rep_weak = db.why(&WhyOptions::new("constant xyzzy_missing")).unwrap();
    assert_eq!(
        rep_weak.status, "unknown",
        "weak embedderless BM25 match must not defeat >=0.55 [Unknown] gate"
    );

    // 3) `--between` validity overlap:
    //    - active fact created before `start` is included;
    //    - fact created before `start` and superseded inside `[start, end]` is included;
    //    - fact superseded before `start` is excluded.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let future_start = now + 86_400;
    let future_end = now + 2 * 86_400;
    let rep_between = db
        .why(&WhyOptions::new("src/auth/mod.rs").between(future_start, future_end))
        .unwrap();
    assert_eq!(
        rep_between.facts.len(),
        1,
        "active prior governing fact must be included in future --between window"
    );

    // Supersede `decision.auth-hmac` now; a window strictly AFTER now excludes the superseded old version
    // while keeping the active new version!
    let mut m_auth2 = Memory::new(
        "Use Ed25519 signatures in src/auth/mod.rs.",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    m_auth2
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/auth/mod.rs"]));
    let (id_auth2, _) = db.remember_keyed(m_auth2, "decision.auth-hmac").unwrap();
    db.confirm_memory(&id_auth2.to_string(), ConfirmOpts::via("cli"))
        .unwrap();
    let rep_after_sup = db
        .why(&WhyOptions::new("src/auth/mod.rs").between(future_start, future_end))
        .unwrap();
    assert_eq!(rep_after_sup.facts.len(), 1);
    assert_eq!(rep_after_sup.facts[0].id, id_auth2.to_string());
    assert!(
        rep_after_sup.history.is_empty(),
        "version superseded before window start should be excluded"
    );
    // A window overlapping `now` includes BOTH the superseded v1 AND v2!
    let rep_overlap = db
        .why(&WhyOptions::new("src/auth/mod.rs").between(now - 60, now + 60))
        .unwrap();
    assert_eq!(rep_overlap.facts.len(), 1);
    assert_eq!(rep_overlap.history.len(), 1);

    // 4) KeySlot isolation for Scope::Private agents sharing the same key name.
    let mut priv_a = Memory::new(
        "Agent A decision",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-a")
    .with_scope(Scope::Private);
    priv_a
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/slot_a.rs"]));
    let (id_a, _) = db.remember_keyed(priv_a, "decision.shared-key").unwrap();
    db.confirm_memory(&id_a.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    let mut priv_b = Memory::new(
        "Agent B decision",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    )
    .with_agent("agent-b")
    .with_scope(Scope::Private);
    priv_b
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["src/slot_b.rs"]));
    let (id_b, _) = db.remember_keyed(priv_b, "decision.shared-key").unwrap();
    db.confirm_memory(&id_b.to_string(), ConfirmOpts::via("cli"))
        .unwrap();

    let rep_a = db.why(&WhyOptions::new("src/slot_a.rs")).unwrap();
    assert_eq!(rep_a.facts.len(), 1);
    assert_eq!(rep_a.facts[0].id, id_a.to_string());
    assert!(
        !rep_a.facts.iter().any(|e| e.id == id_b.to_string()),
        "agent-b's private slot must not be merged into agent-a's lineage"
    );

    // 5) `related_tasks` filters out unverified SECURITY finding tasks and private-visibility tasks.
    let mut fspec = FindingSpec::new("RB-999.1", "SECURITY", "HIGH", "Secret timing bug");
    fspec.refs = vec!["src/auth/mod.rs".into()];
    db.finding_add(&fspec).unwrap();

    let mut sec_task = TaskSpec::new("Fix RB-999.1 silently");
    sec_task.refs = vec!["src/auth/mod.rs".into(), "RB-999.1".into()];
    db.task_add(&sec_task).unwrap();

    let mut priv_task = TaskSpec::new("Private task secret");
    priv_task.refs = vec!["src/auth/mod.rs".into()];
    let (priv_t, _) = db.task_add(&priv_task).unwrap();
    let mut priv_m = db.get(&priv_t.id).unwrap();
    priv_m
        .metadata
        .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
    db.remember(priv_m).unwrap();

    let mut ok_task = TaskSpec::new("Refactor auth tests");
    ok_task.refs = vec!["src/auth/mod.rs".into()];
    db.task_add(&ok_task).unwrap();

    let rep_tasks = db.why(&WhyOptions::new("src/auth/mod.rs")).unwrap();
    assert!(
        rep_tasks
            .related_tasks
            .iter()
            .any(|t| t.title == "Refactor auth tests"),
        "normal related task should appear"
    );
    assert!(
        !rep_tasks
            .related_tasks
            .iter()
            .any(|t| t.title.contains("RB-999.1")),
        "task referencing unverified SECURITY finding must be excluded"
    );
    assert!(
        !rep_tasks
            .related_tasks
            .iter()
            .any(|t| t.title.contains("Private task secret")),
        "private-visibility task must be excluded by default visibility"
    );
    assert!(
        rep_tasks.related_findings.is_empty(),
        "unverified SECURITY finding must be excluded"
    );

    db.close().unwrap();
}

#[test]
fn rb026_3_federated_why_framing_precedence_coordination_and_degraded() {
    let dir = tempfile::tempdir().unwrap();
    let p_path = dir.path().join("primary.mnemo");
    let ext_path = dir.path().join("playbook.mnemo");
    let missing_path = dir.path().join("missing.mnemo");

    // Primary: older confirmed fact on `src/shared.rs`, NOTHING on `src/ext_only.rs`.
    {
        let mut p = Mnemo::create(&p_path, PW, fast_cfg(4)).unwrap();
        p.set_author(Some("alice".into()));
        let mut mf = Memory::new(
            "Primary project invariant for shared module.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        mf.metadata
            .insert(MNEMO_META_REFS.into(), json!(["src/shared.rs"]));
        let (id, _) = p.remember_keyed(mf, "decision.primary-shared").unwrap();
        p.confirm_memory(&id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();
        p.flush().unwrap();
        p.close().unwrap();
    }

    std::thread::sleep(Duration::from_millis(1100));

    // External `:ro` playbook: newer confirmed fact on `src/shared.rs`, confirmed fact on
    // `src/ext_only.rs`, PLUS external task/finding/open question that MUST NOT leak!
    {
        let mut e = Mnemo::create(&ext_path, PW, fast_cfg(4)).unwrap();
        e.set_author(Some("ops".into()));
        let mut mf1 = Memory::new(
            "External playbook suggestion for shared module.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        mf1.metadata
            .insert(MNEMO_META_REFS.into(), json!(["src/shared.rs"]));
        let (id1, _) = e.remember_keyed(mf1, "playbook.shared").unwrap();
        e.confirm_memory(&id1.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        let mut mf2 = Memory::new(
            "External playbook rule for ext_only.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        mf2.metadata
            .insert(MNEMO_META_REFS.into(), json!(["src/ext_only.rs"]));
        let (id2, _) = e.remember_keyed(mf2, "playbook.ext-only").unwrap();
        e.confirm_memory(&id2.to_string(), ConfirmOpts::via("cli"))
            .unwrap();

        let mut ext_task = TaskSpec::new("EXTERNAL_PLAYBOOK_TASK_DO_NOT_LEAK");
        ext_task.refs = vec!["src/shared.rs".into()];
        e.task_add(&ext_task).unwrap();

        let mut ext_f = FindingSpec::new("EXT-001.1", "CORRECTNESS", "LOW", "EXTERNAL_FINDING");
        ext_f.refs = vec!["src/shared.rs".into()];
        e.finding_add(&ext_f).unwrap();

        e.essence_add(
            EssenceScope::Project,
            EssenceSection::Open,
            "EXTERNAL_OPEN_QUESTION about src/shared.rs",
            None,
        )
        .unwrap();
        e.flush().unwrap();
        e.close().unwrap();
    }

    let primary_shared = Mnemo::open_shared(&p_path, PW, SharedOptions::default()).unwrap();
    let mut set = BrainSet::new(Some(primary_shared)).unwrap();
    let pw_sec = mnemo_engine::keys::Secret::Passphrase(PW.to_string().into());
    set.attach_open(
        AttachSpec::parse(&format!("playbook:{}:ro", ext_path.display())).unwrap(),
        &pw_sec,
        SharedOptions::default(),
    )
    .unwrap();
    set.attach_open(
        AttachSpec::parse(&format!("broken:{}:ro", missing_path.display())).unwrap(),
        &pw_sec,
        SharedOptions::default(),
    )
    .unwrap();

    // 1) Shared target: primary sorts strictly ahead of newer `:ro`, FEDERATED_FRAMING + external tag,
    //    no external tasks/findings/open_questions, and degraded brain notice surfaced!
    let rep = set.why(&WhyOptions::new("src/shared.rs")).unwrap();
    assert!(rep.federated);
    assert_eq!(rep.status, "known");
    assert_eq!(rep.facts.len(), 2);
    assert_eq!(
        rep.facts[0].brain.as_deref(),
        Some("primary"),
        "primary fact MUST sort ahead of newer :ro attached fact"
    );
    assert_eq!(rep.facts[1].brain.as_deref(), Some("playbook"));
    assert!(
        rep.related_tasks.is_empty(),
        "external attached tasks must not leak into federated why"
    );
    assert!(
        rep.related_findings.is_empty(),
        "external attached findings must not leak into federated why"
    );
    assert!(
        rep.open_questions.is_empty(),
        "external attached open questions must not leak into federated why"
    );
    assert!(
        rep.degraded.iter().any(|d| d.starts_with("broken:")),
        "degraded attached brain must be surfaced: {:?}",
        rep.degraded
    );
    let (mcp_text, _) = rep.render_mcp(4096);
    assert!(
        mcp_text.starts_with(guide::FEDERATED_FRAMING),
        "federated why must use FEDERATED_FRAMING:\n{mcp_text}"
    );
    assert!(
        mcp_text.contains("[brain=playbook mode=ro external]"),
        "attached entry must carry external provenance tag:\n{mcp_text}"
    );
    assert!(mcp_text.contains("Degraded brains:"));

    // 2) Target present ONLY on `:ro` attached brain -> explicit primary-unknown precedence!
    let rep_ext = set.why(&WhyOptions::new("src/ext_only.rs")).unwrap();
    assert_eq!(rep_ext.status, "unknown_primary_attached_only");
    assert_eq!(
        rep_ext.status_badge,
        "[Unknown on primary · attached Fact only]"
    );

    // 3) Explicit `brain` filter works on BrainSet::why (primary vs playbook vs unknown).
    let rep_p_only = set
        .why(&WhyOptions::new("src/shared.rs").brain("primary"))
        .unwrap();
    assert!(!rep_p_only.federated);
    assert_eq!(rep_p_only.facts.len(), 1);
    assert_eq!(rep_p_only.facts[0].brain.as_deref(), Some("primary"));

    let rep_pb_only = set
        .why(&WhyOptions::new("src/shared.rs").brain("playbook"))
        .unwrap();
    assert!(rep_pb_only.federated);
    assert_eq!(rep_pb_only.facts.len(), 1);
    assert_eq!(rep_pb_only.facts[0].brain.as_deref(), Some("playbook"));

    assert!(set
        .why(&WhyOptions::new("src/shared.rs").brain("nope"))
        .is_err());

    // 4) MCP `why` accepts `brain` parameter and frames federated response with FEDERATED_FRAMING!
    let mut child = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args([
            "serve",
            "--mcp",
            "--shared",
            "--attach",
            &format!("playbook:{}:ro", ext_path.display()),
            p_path.to_str().unwrap(),
        ])
        .env("MNEMO_PASSPHRASE", PW)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut call = |req: Value| -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let _ = call(json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}
    }));
    let r = call(json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "why", "arguments": {"target": "src/shared.rs", "brain": "playbook", "format": "json"}}
    }));
    assert_eq!(r["result"]["isError"], json!(false), "{r}");
    let body: Value =
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["framing"], json!(guide::FEDERATED_FRAMING));
    assert_eq!(body["report"]["facts"].as_array().unwrap().len(), 1);
    assert_eq!(body["report"]["facts"][0]["brain"], json!("playbook"));
    drop(stdin);
    let _ = child.wait();
}

#[test]
fn rb026_4_pre_tool_use_zero_git_fast_noop_and_consolidation_prefilter() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    let keystore = dir.path().join("keystore");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&keystore).unwrap();
    git_cmd(&repo, &home, &["init", "-q"], &[]);

    // Initialize a project brain with ZERO anchored refs.
    let init = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args(["init", "--dimensions", "4"])
        .current_dir(&repo)
        .env("HOME", &home)
        .env("MNEMO_DEV_KEYSTORE", &keystore)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .output()
        .unwrap();
    assert!(init.status.success());

    let brain = repo.join(".git/mnemo/project.mnemo");
    let payload = json!({
        "session_id": "perf-1",
        "cwd": repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": repo.join("src/foo.rs").to_string_lossy() }
    })
    .to_string();

    // First call populates the empty `hook.guardrail-refs` sidecar (`v1 <stamp>`).
    let run_hook = |empty_path: bool| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
        c.args(["hook", "pre-tool-use", "--client", "claude-code"])
            .current_dir(&repo)
            .env("HOME", &home)
            .env("MNEMO_DEV_KEYSTORE", &keystore)
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if empty_path {
            // Strip PATH so `git` cannot be spawned at all!
            c.env("PATH", "");
        }
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    let warm = run_hook(true);
    assert!(warm.status.success());
    assert!(String::from_utf8_lossy(&warm.stdout).trim().is_empty());

    // Verify `hook.guardrail-refs` was written as empty `v1 <stamp>`, and second call
    // succeeds with empty PATH (zero git subprocesses) and silent exit 0!
    let cached = mnemo_engine::sidecar_notes::read(&brain, "hook.guardrail-refs").unwrap();
    assert!(cached.starts_with("v1 "), "{cached}");
    assert_eq!(cached.split_whitespace().count(), 2, "{cached}");

    let fast = run_hook(true);
    assert!(fast.status.success());
    assert!(String::from_utf8_lossy(&fast.stdout).trim().is_empty());

    // Test `consolidation_activity` pre-filtering old turns before `last_fact_ts`.
    let store = mnemo_engine::keys::DirKeyStore::new(keystore);
    let resolved =
        match mnemo_engine::keys::resolve(&brain, Some(&store), Duration::from_secs(5)).unwrap() {
            mnemo_engine::keys::Resolution::Found(r) => r.secret,
            _ => panic!("missing dev key"),
        };
    let mut db = match resolved {
        mnemo_engine::keys::Secret::Passphrase(p) => Mnemo::open(&brain, &p).unwrap(),
        mnemo_engine::keys::Secret::Key(k) => Mnemo::open_with_key(&brain, &k).unwrap(),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    db.set_embedder(Box::new(DummyEmb)).unwrap();
    db.ingest_thread(
        "t-old",
        &[
            ThreadTurn {
                turn_id: "old-1".into(),
                role: "user".into(),
                content: "Old turn before decision".into(),
                timestamp: Some(now - 3600),
            },
            ThreadTurn {
                turn_id: "old-2".into(),
                role: "assistant".into(),
                content: "Old reply".into(),
                timestamp: Some(now - 3500),
            },
        ],
    )
    .unwrap();
    // Write a fact AFTER old turns -> old turns must be skipped by RowV9 pre-filter.
    let mut after_old = Memory::new(
        "Recorded decision",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    after_old.created_at = now - 60;
    let (_fid, _) = db.remember_keyed(after_old, "decision.after-old").unwrap();
    let act0 = db.consolidation_activity(None, None, None).unwrap();
    assert_eq!(act0.non_marker_turns_since, 0);

    // Add 1 new turn strictly after the fact -> count is exactly 1.
    db.ingest_thread(
        "t-new",
        &[ThreadTurn {
            turn_id: "new-1".into(),
            role: "user".into(),
            content: "New turn after decision".into(),
            timestamp: Some(now),
        }],
    )
    .unwrap();
    let act1 = db.consolidation_activity(None, None, None).unwrap();
    assert_eq!(act1.non_marker_turns_since, 1);
    db.close().unwrap();
}

#[test]
fn rb026_5_inspect_surfaces_git_ref_drift_as_stale() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    git_cmd(&repo, &home, &["init", "-q"], &[]);
    std::fs::write(repo.join("src/drifted.rs"), "pub fn v1() {}\n").unwrap();
    git_cmd(&repo, &home, &["add", "."], &[]);
    git_cmd(
        &repo,
        &home,
        &["commit", "-q", "-m", "initial"],
        &[
            ("GIT_AUTHOR_DATE", "2025-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2025-01-01T00:00:00Z"),
        ],
    );

    let brain = repo.join(".git/mnemo/project.mnemo");
    std::fs::create_dir_all(brain.parent().unwrap()).unwrap();
    {
        let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
        let mut m = Memory::new(
            "Keep drifted.rs pure.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        m.metadata
            .insert(MNEMO_META_REFS.into(), json!(["src/drifted.rs"]));
        let (id, _) = db.remember_keyed(m, "decision.drifted").unwrap();
        db.confirm_memory(&id.to_string(), ConfirmOpts::via("cli"))
            .unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }

    // Advance `src/drifted.rs` in git strictly after the memory was created.
    std::fs::write(repo.join("src/drifted.rs"), "pub fn v2_drifted() {}\n").unwrap();
    git_cmd(&repo, &home, &["add", "src/drifted.rs"], &[]);
    git_cmd(
        &repo,
        &home,
        &["commit", "-q", "-m", "drift file"],
        &[
            ("GIT_AUTHOR_DATE", "2030-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2030-01-01T00:00:00Z"),
        ],
    );

    let mut child = Command::new(env!("CARGO_BIN_EXE_mnemo"))
        .args(["inspect", brain.to_str().unwrap()])
        .current_dir(&repo)
        .env("MNEMO_PASSPHRASE", PW)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut url = String::new();
    for _ in 0..20 {
        let mut line = String::new();
        if stdout.read_line(&mut line).unwrap() == 0 {
            break;
        }
        if let Some(pos) = line.find("http://127.0.0.1:") {
            url = line[pos..].trim().to_string();
            break;
        }
    }
    assert!(!url.is_empty(), "inspect failed to print URL");
    let (host_port, code) = {
        let rest = url.strip_prefix("http://").unwrap();
        let (hp, q) = rest.split_once("/?c=").unwrap();
        (hp.to_string(), q.to_string())
    };

    let get_json = |path_q: &str| -> Value {
        let mut stream = TcpStream::connect(&host_port).unwrap();
        let req =
            format!("GET {path_q} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).unwrap();
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let (_, body) = text.split_once("\r\n\r\n").unwrap();
        serde_json::from_str(body).unwrap()
    };

    let sess = get_json(&format!("/api/session?c={code}"));
    let token = sess["token"].as_str().unwrap().to_string();

    let overview = get_json(&format!("/api/overview?t={token}"));
    assert!(
        overview["epistemic"]["stale"].as_u64().unwrap_or(0) >= 1,
        "drifted ref memory must count in overview.epistemic.stale: {overview}"
    );
    let mems = get_json(&format!("/api/memories?t={token}"));
    let items = mems["memories"].as_array().unwrap();
    let drifted_row = items
        .iter()
        .find(|m| m["key"] == json!("decision.drifted"))
        .expect("decision.drifted missing from /api/memories");
    assert_eq!(drifted_row["epistemic"], json!("stale"));
    assert_eq!(drifted_row["epistemic_badge"], json!("[Stale | drifted]"));

    let _ = child.kill();
    let _ = child.wait();
}
