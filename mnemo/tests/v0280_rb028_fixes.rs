//! v0.28.0 fix round 1 (`v0280-4f`): targeted regression tests for REVIEWER-B
//! findings `RB-028.1`, `RB-028.2`, `RB-028.3`, and `RB-028.4`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use mnemo_engine::{
    parse_commit_batch_json,
    render::{render, RenderColumn, RenderFilter, RenderFormat, RenderOptions},
    CommitBatch, DoctorOptions, DoctorStatus, EssenceOp, EssenceOpKind, EssenceScope,
    EssenceSection, KeyedMemory, Memory, MemoryType, Mnemo, MnemoConfig, PolicyMode, PolicyPreset,
    PrivacyPolicy, ThreadTurn, TurnPolicy, MNEMO_META_PINNED, MNEMO_META_PIN_SCOPE,
};
#[cfg(unix)]
use mnemo_engine::{
    path_is_ignored, path_is_protected, CanonicalLinkStatState, CanonicalLinkVerifyState,
    MnemoIgnore,
};
use serde_json::{json, Value};

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

struct Harness {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
    keystore: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let home = tmp.path().join("home");
        let keystore = tmp.path().join("keystore");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&keystore).unwrap();

        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git init failed");

        let h = Self {
            _tmp: tmp,
            repo,
            home,
            keystore,
        };
        let out = h.mnemo(
            &[
                "onboard",
                "--yes",
                "--no-model",
                "--client",
                "claude-code,antigravity",
            ],
            &[],
            None,
        );
        assert!(
            out.status.success(),
            "onboard failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        h
    }

    fn mnemo_in(
        &self,
        cwd: &std::path::Path,
        args: &[&str],
        env: &[(&str, &str)],
        stdin_bytes: Option<&[u8]>,
    ) -> Output {
        let mut cmd = Command::new(mnemo_bin());
        cmd.args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("MNEMO_DEV_KEYSTORE", &self.keystore)
            .env("MNEMO_AGENT", "worker-test")
            .env_remove("MNEMO_PASSPHRASE")
            .env_remove("MNEMO_GUARDRAILS")
            .env_remove("CLAUDE_PROJECT_DIR");
        for (k, v) in env {
            cmd.env(k, v);
        }
        if stdin_bytes.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(bytes) = stdin_bytes {
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn mnemo(&self, args: &[&str], env: &[(&str, &str)], stdin_bytes: Option<&[u8]>) -> Output {
        self.mnemo_in(&self.repo, args, env, stdin_bytes)
    }
}

fn temp_db() -> (tempfile::TempDir, PathBuf, Mnemo) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("test.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: mnemo_engine::KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(&db_path, "test-pass", cfg).unwrap();
    db.set_workspace_root(Some(dir.path().to_path_buf()));
    (dir, db_path, db)
}

// =========================================================================
// RB-028.1: essence, thread, commit_message, doctor essence audit, MCP metadata
// =========================================================================

#[test]
fn rb028_1_policy_covers_essence_threads_commit_message_doctor_and_mcp_metadata() {
    let (dir, _path, mut db) = temp_db();
    let fake_ssn = "123-45-6789";

    // Pre-policy essence item containing PII (so doctor must audit ROW_KIND_ESSENCE later).
    let pre_ess_id = db
        .essence_add_with_vector(
            EssenceScope::Project,
            EssenceSection::Open,
            &format!("Legacy open item referencing SSN {fake_ssn}"),
            None,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .unwrap();
    db.flush().unwrap();

    // Enable strict policy (secrets + pii = Reject, ignore taxes/**).
    let mut pol = PolicyPreset::PersonalFinance.build();
    pol.ignore.push("taxes/**".into());
    db.set_policy(pol).unwrap();
    std::fs::write(dir.path().join(".mnemoignore"), "private_docs/**\n").unwrap();

    // 1. Doctor audit MUST flag the pre-existing live essence item (without echoing SSN!).
    let doc = db.doctor(&DoctorOptions::default()).unwrap();
    let pol_chk = doc.checks.iter().find(|c| c.id == "policy").unwrap();
    assert_eq!(pol_chk.status, DoctorStatus::Warn);
    assert!(
        pol_chk.count >= 1,
        "expected essence violation in doctor: {pol_chk:?}"
    );
    assert!(!pol_chk.summary.contains(fake_ssn));

    // 2. Direct essence_add / essence_append_timeline / essence_update reject PII & ignored refs!
    let e_add_pii = db.essence_add_with_vector(
        EssenceScope::Project,
        EssenceSection::Decisions,
        &format!("Use SSN {fake_ssn}"),
        None,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    assert!(e_add_pii.is_err());
    assert!(!e_add_pii.unwrap_err().to_string().contains(fake_ssn));

    let e_add_ref = db.essence_add_with_vector(
        EssenceScope::Project,
        EssenceSection::Decisions,
        "Clean text",
        Some(vec!["taxes/2026.csv".into()]),
        vec![1.0, 0.0, 0.0, 0.0],
    );
    assert!(e_add_ref.is_err(), "essence_add ignored ref must fail");

    let e_tl_pii = db.essence_append_timeline_with_vector(
        EssenceScope::Project,
        &format!("Timeline SSN {fake_ssn}"),
        None,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    assert!(e_tl_pii.is_err());

    let e_upd_pii = db.essence_update(&pre_ess_id, &format!("Updated SSN {fake_ssn}"), None);
    assert!(e_upd_pii.is_err());
    let e_upd_ref = db.essence_update(
        &pre_ess_id,
        "Clean update",
        Some(vec!["private_docs/note.md".into()]),
    );
    assert!(
        e_upd_ref.is_err(),
        "essence_update .mnemoignore ref must fail"
    );

    // 3. Direct ingest_thread_with_vectors rejects PII in turns!
    let turn = ThreadTurn {
        turn_id: "t1".into(),
        role: "user".into(),
        content: format!("My SSN is {fake_ssn}"),
        timestamp: Some(1_700_000_000),
    };
    let t_err = db.ingest_thread_with_vectors(
        "th-1",
        std::slice::from_ref(&turn),
        &[vec![1.0, 0.0, 0.0, 0.0]],
    );
    assert!(t_err.is_err());
    assert!(!t_err.unwrap_err().to_string().contains(fake_ssn));
    assert!(db.ingest_thread_texts("th-1", &[turn]).is_err());

    // 4. commit_deltas rejects PII in commit_message and ignored refs in essence_ops[].refs!
    let bad_msg_batch = CommitBatch {
        facts: vec![KeyedMemory::new(
            Memory::new("Safe fact", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
            Some("k.safe".into()),
        )],
        event_id: Some("evt-bad-msg".into()),
        commit_message: Some(format!("Commit with SSN {fake_ssn}")),
        ..Default::default()
    };
    let cm_err = db.commit_deltas(bad_msg_batch);
    assert!(cm_err.is_err(), "PII in commit_message must be rejected");
    assert!(!cm_err.unwrap_err().to_string().contains(fake_ssn));

    let bad_ess_ref_batch = CommitBatch {
        essence_ops: vec![EssenceOp {
            kind: EssenceOpKind::Add,
            scope: Some(EssenceScope::Project),
            section: Some(EssenceSection::Next),
            id: None,
            text: Some("Check taxes".into()),
            refs: Some(vec!["taxes/w2.pdf".into()]),
        }],
        ..Default::default()
    };
    assert!(
        db.commit_deltas(bad_ess_ref_batch).is_err(),
        "commit_deltas essence_ops[].refs ignored path must be rejected"
    );

    // 5. Under Redact mode, commit_message & essence & turns are redacted (never stored raw)!
    let redact_pol = PrivacyPolicy {
        pii: PolicyMode::Redact,
        ..Default::default()
    };
    db.set_policy(redact_pol).unwrap();

    let red_ess = db
        .essence_add_with_vector(
            EssenceScope::Project,
            EssenceSection::State,
            &format!("Client SSN {fake_ssn}"),
            None,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .unwrap();
    let stored_ess = db.get(&red_ess).unwrap();
    assert!(!stored_ess.content.contains(fake_ssn));
    assert!(stored_ess.content.contains("[redacted:"));

    let red_batch = CommitBatch {
        facts: vec![KeyedMemory::new(
            Memory::new("Clean fact", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
            Some("k.red-msg".into()),
        )],
        event_id: Some("evt-red-msg".into()),
        commit_message: Some(format!("Message carrying {fake_ssn}")),
        ..Default::default()
    };
    let rep = db.commit_deltas(red_batch).unwrap();
    assert!(!rep.commit_message.as_deref().unwrap().contains(fake_ssn));
    assert!(rep
        .commit_message
        .as_deref()
        .unwrap()
        .contains("[redacted:"));

    // 6. MCP attached `:rw` brain: `apply_primary_policy_to_mcp_args` rejects PII in metadata / metadata_set!
    let h = Harness::new();
    let attached_path = h.repo.join("attached.mnemo");
    let cfg = MnemoConfig {
        dimensions: 384,
        kdf: mnemo_engine::KdfParams::fast(),
        ..Default::default()
    };
    let mut adb = Mnemo::create(&attached_path, "att-pw", cfg).unwrap();
    adb.flush().unwrap();
    drop(adb);

    // Enable PII reject on primary brain via CLI.
    assert!(h
        .mnemo(&["policy", "set", "--pii", "reject"], &[], None)
        .status
        .success());

    let mut vec384 = vec![0.0f32; 384];
    vec384[0] = 1.0;
    let payload = format!(
        "{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{
                "name":"remember",
                "arguments":{
                    "brain":"extra",
                    "content":"Innocent content",
                    "vector":vec384,
                    "metadata":{"nested":{"ssn":fake_ssn}}
                }
            }
        })
    );
    let attach_spec = format!("extra:{}:rw", attached_path.display());
    let out = h.mnemo(
        &["serve", "--mcp", "--shared", "--attach", &attach_spec],
        &[("MNEMO_PASSPHRASE", "att-pw")],
        Some(payload.as_bytes()),
    );
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let resp: Value = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("id") == Some(&json!(1)))
        .expect("missing MCP response");
    assert!(
        resp.get("error").is_some() || resp["result"]["isError"] == json!(true),
        "expected primary policy to reject PII in attached metadata: {resp}"
    );
    assert!(!resp.to_string().contains(fake_ssn));
}

// =========================================================================
// RB-028.2: Antigravity upgrade, render --out subdir cwd, link swap, abs symlink
// =========================================================================

#[test]
fn rb028_2_antigravity_upgrade_subdir_render_link_swap_and_abs_symlink() {
    // 1. Antigravity bare upgrade re-run from v0.23.0-v0.27.0 adds PreToolUse!
    let h = Harness::new();
    let hooks_path = h.repo.join(".agents/plugins/mnemo/hooks.json");
    let legacy_hooks = json!({
        "mnemo": {
            "SessionStart": [{"type": "command", "command": "mnemo hook session-start --client antigravity", "timeout": 15}],
            "PreInvocation": [{"type": "command", "command": "mnemo hook user-prompt --client antigravity", "timeout": 10}],
            "Stop": [{"type": "command", "command": "mnemo hook stop --client antigravity", "timeout": 30}]
        }
    });
    std::fs::write(
        &hooks_path,
        serde_json::to_string_pretty(&legacy_hooks).unwrap(),
    )
    .unwrap();

    let upgrade = h.mnemo(
        &["onboard", "--yes", "--no-model", "--client", "antigravity"],
        &[],
        None,
    );
    assert!(
        upgrade.status.success(),
        "bare upgrade failed: {}",
        String::from_utf8_lossy(&upgrade.stderr)
    );
    let upgraded_text = std::fs::read_to_string(&hooks_path).unwrap();
    assert!(
        upgraded_text.contains("PreToolUse"),
        "bare upgrade of legacy Antigravity hooks.json must enable PreToolUse:\n{upgraded_text}"
    );

    // Explicit --no-guardrails still removes PreToolUse.
    let no_g = h.mnemo(
        &[
            "onboard",
            "--yes",
            "--no-model",
            "--no-guardrails",
            "--client",
            "antigravity",
        ],
        &[],
        None,
    );
    assert!(no_g.status.success());
    assert!(!std::fs::read_to_string(&hooks_path)
        .unwrap()
        .contains("PreToolUse"));

    // 2. `mnemo render --out w2.csv` run from subdirectory `<repo>/taxes` MUST be blocked!
    assert!(h
        .mnemo(
            &[
                "policy",
                "add",
                "--ignore",
                "taxes/**",
                "--protect-read-only",
                "taxes/**"
            ],
            &[],
            None
        )
        .status
        .success());
    let taxes_dir = h.repo.join("taxes");
    std::fs::create_dir_all(&taxes_dir).unwrap();
    let mut vec384 = vec![0.0f32; 384];
    vec384[0] = 1.0;
    let bpath = h.repo.join("b.json");
    std::fs::write(
        &bpath,
        serde_json::to_string(&json!({
            "facts": [{"key": "rule.a", "content": "Keep clean", "pinned": true, "vector": vec384}]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(h
        .mnemo(
            &["commit", "--from-json", bpath.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());

    let subdir_render = h.mnemo_in(
        &taxes_dir,
        &["render", "--pinned", "--format", "csv", "--out", "w2.csv"],
        &[],
        None,
    );
    assert!(
        !subdir_render.status.success(),
        "render --out w2.csv from taxes/ subdir must be refused!"
    );
    assert!(!taxes_dir.join("w2.csv").exists());

    // 3. `canonical_links_verify` & `canonical_links_stat` MUST block post-link symlink swaps without hashing!
    #[cfg(unix)]
    {
        let (_dir, _path, mut db) = temp_db();
        let root = db.workspace_root().unwrap().to_path_buf();
        let target = root.join("docs").join("spec.md");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "original canonical spec\n").unwrap();

        db.link_canonical("docs/spec.md", "canonical", Some("arch"), None)
            .unwrap();

        // Replace linked file with a symlink pointing outside workspace root!
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), "SECRET OUTSIDE CONTENT\n").unwrap();
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(outside.path(), &target).unwrap();

        let stats = db.canonical_links_stat(None).unwrap();
        assert_eq!(stats[0].state, CanonicalLinkStatState::Blocked);

        let checks = db.canonical_links_verify().unwrap();
        assert!(
            matches!(checks[0].state, CanonicalLinkVerifyState::Blocked { .. }),
            "post-link symlink swap must return Blocked (never hash target): {:?}",
            checks[0].state
        );
        let doc = db.doctor(&DoctorOptions::default()).unwrap();
        let lchk = doc
            .checks
            .iter()
            .find(|c| c.id == "canonical_links")
            .unwrap();
        assert_eq!(lchk.status, DoctorStatus::Issue);

        // 4. Absolute in-repo symlink pointing outside root MUST trigger `outside-root` in
        // `path_is_protected` and `path_is_ignored` (`RB-028.2`)!
        let abs_sym_str = target.to_string_lossy().into_owned();
        let protect_rules = vec!["taxes/**".to_string()];
        assert_eq!(
            path_is_protected(&protect_rules, Some(&root), &abs_sym_str).as_deref(),
            Some("outside-root"),
            "absolute in-repo symlink escaping root must be blocked by path_is_protected"
        );
        let pol = PrivacyPolicy {
            ignore: vec!["taxes/**".to_string()],
            ..Default::default()
        };
        assert_eq!(
            path_is_ignored(&pol, &MnemoIgnore::default(), Some(&root), &abs_sym_str).as_deref(),
            Some("outside-root"),
            "absolute in-repo symlink escaping root must be blocked by path_is_ignored"
        );
    }
}

// =========================================================================
// RB-028.3 & RB-028.4: digest invariance, pin_scope, whitespace keys, render PII
// =========================================================================

#[test]
fn rb028_3_and_4_digest_invariance_pin_scope_whitespace_key_and_render_pii() {
    // 1. parse_commit_batch_json: pin_scope implies pinned=true; pinned=false + pin_scope rejected.
    let ok_batch = parse_commit_batch_json(
        &json!({
            "facts": [{
                "key": "rule.pin-implied",
                "content": "Always verify tags.",
                "pin_scope": "release",
                "vector": [1.0, 0.0, 0.0, 0.0]
            }]
        }),
        None,
        "cli",
    )
    .unwrap();
    assert_eq!(
        ok_batch.facts[0].memory.metadata.get(MNEMO_META_PINNED),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        ok_batch.facts[0].memory.metadata.get(MNEMO_META_PIN_SCOPE),
        Some(&Value::String("release".into()))
    );

    let bad_pin = parse_commit_batch_json(
        &json!({
            "facts": [{
                "key": "rule.conflict",
                "content": "Conflicting pin",
                "pinned": false,
                "pin_scope": "release",
                "vector": [1.0, 0.0, 0.0, 0.0]
            }]
        }),
        None,
        "cli",
    );
    assert!(
        bad_pin.is_err(),
        "pinned=false + pin_scope must be rejected"
    );

    // 2. Whitespace-only keys & trimmed duplicates rejected in Step 1 of commit_deltas.
    let (_dir, _path, mut db) = temp_db();
    let ws_batch = CommitBatch {
        facts: vec![KeyedMemory::new(
            Memory::new("x", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
            Some("   \t ".into()),
        )],
        ..Default::default()
    };
    assert!(
        db.commit_deltas(ws_batch).is_err(),
        "whitespace-only key must be rejected in Step 1"
    );

    let dup_trim_batch = CommitBatch {
        facts: vec![
            KeyedMemory::new(
                Memory::new("a", MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]),
                Some("k.dup".into()),
            ),
            KeyedMemory::new(
                Memory::new("b", MemoryType::Semantic, vec![0.0, 1.0, 0.0, 0.0]),
                Some(" k.dup ".into()),
            ),
        ],
        ..Default::default()
    };
    assert!(
        db.commit_deltas(dup_trim_batch).is_err(),
        "trimmed duplicate key must be rejected in Step 1"
    );

    // 3. Cross-surface `event_digest` invariance: commit_deltas_with_preembedded
    // produces the EXACT same digest for dry_run=true and dry_run=false with
    // pre-embedded vectors, and idempotently replays!
    let make_batch = |dry_run: bool| CommitBatch {
        facts: vec![KeyedMemory::new(
            Memory::new("Cross-surface fact", MemoryType::Semantic, Vec::new()),
            Some("k.xsurf".into()),
        )],
        event_id: Some("evt-xsurf-1".into()),
        commit_message: Some("Same payload".into()),
        dry_run,
        turn_policy: TurnPolicy::Archive,
        ..Default::default()
    };
    let d1 = db
        .commit_deltas_with_preembedded(
            make_batch(true),
            vec![Some(vec![1.0, 0.0, 0.0, 0.0])],
            Vec::new(),
            Vec::new(),
            true,
        )
        .unwrap();
    let d2 = db
        .commit_deltas_with_preembedded(
            make_batch(false),
            vec![Some(vec![1.0, 0.0, 0.0, 0.0])],
            Vec::new(),
            Vec::new(),
            true,
        )
        .unwrap();
    assert_eq!(
        d1.event_digest, d2.event_digest,
        "dryRun:true and dryRun:false digests must match identically"
    );
    let d3 = db
        .commit_deltas_with_preembedded(
            make_batch(false),
            vec![Some(vec![0.0, 1.0, 0.0, 0.0])],
            Vec::new(),
            Vec::new(),
            true,
        )
        .unwrap();
    assert!(
        d3.already_applied,
        "exact replay with pre-embedded vector must be idempotent"
    );
    assert_eq!(d3.event_digest, d2.event_digest);

    // 4. `mnemo render` redacts pre-policy PII and custom_patterns when active policy enables them (`RB-028.4`)!
    let fake_ssn = "123-45-6789";
    let custom_tok = "ACME-SECRET-777";
    let mut pre_mem = Memory::new(
        format!("Pre-policy record with SSN {fake_ssn} and {custom_tok}"),
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    pre_mem
        .metadata
        .insert(MNEMO_META_PINNED.into(), Value::Bool(true));
    db.remember_keyed(pre_mem, "fact.pre-policy").unwrap();
    db.flush().unwrap();

    // Now enable policy.privacy with pii=Reject and custom_patterns=[ACME-SECRET-*].
    let pol = PrivacyPolicy {
        pii: PolicyMode::Reject,
        custom_mode: PolicyMode::Reject,
        custom_patterns: vec!["ACME-SECRET-*".into()],
        ..Default::default()
    };
    db.set_policy(pol).unwrap();

    let rendered = render(
        &mut db,
        &RenderOptions {
            filter: RenderFilter::Pinned { scope: None },
            columns: vec![RenderColumn::Key, RenderColumn::Content],
            format: RenderFormat::Markdown,
        },
    )
    .unwrap();
    assert!(rendered.output.contains("fact.pre-policy"));
    assert!(
        !rendered.output.contains(fake_ssn),
        "render must redact pre-policy SSN under active policy:\n{}",
        rendered.output
    );
    assert!(
        !rendered.output.contains(custom_tok),
        "render must redact pre-policy custom pattern under active policy:\n{}",
        rendered.output
    );
    assert!(rendered.output.contains("[redacted:"));
}
