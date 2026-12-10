//! v0.26.0 PR 1 (`v0260-1`, `spec.v0260` rev 2) integration tests:
//! 1. Deterministic 4-state epistemic classifier (`Fact`, `Unconfirmed`,
//!    `Hypothesis`, `Stale`, `Superseded`, `Unknown`) + pre-v0.26.0 neutral
//!    backward compatibility (`REV-031.3`).
//! 2. Store `confirm_memory` (by ULID & live key, ref merging, CRDT HLC/ver
//!    advancement, refusal of tombstones / superseded / non-fact system kinds).
//! 3. Strictly opt-in `confirm_from_commit` (`Mnemo-Ref:` trailer promotion
//!    only; NEVER implicit diff-path promotion, `REV-031.4`).
//! 4. CLI `mnemo confirm`, `remember` / `update` (`--epistemic`, `--confirm`),
//!    and `recall --confirmed` + actionable 1-line empty-brain hint.
//! 5. MCP `confirm`, `remember` / `update` (`epistemic`, `confirm`), `recall`
//!    (`confirmed: true` + hint), and `RB-025.2` primary-only `brain` refusal.
//! 6. Polish fix (a): strictly read-only `doctor` `essence_freshness` check
//!    (`REV-023.2`).
//! 7. Polish fix (b): `MNEMO_PERSONAL_BRAIN` under a symlinked ancestor dir
//!    succeeds while default `~/.mnemo/personal.mnemo` still refuses symlinks
//!    (`fact.personal-brain-env-symlink`, `RB-011.2`).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use mnemo_engine::{
    classify_memory, confirmed_empty_hint, is_confirmed_active, parse_commit_trailers, ConfirmOpts,
    DoctorOptions, DoctorStatus, EpistemicState, EssenceScope, EssenceSection, FindingSpec,
    KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, RecallRequest, TaskSpec, ThreadTurn,
    MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA,
    MNEMO_META_EPISTEMIC, MNEMO_META_HLC, MNEMO_META_REFS, MNEMO_META_SOURCE_THREAD,
    MNEMO_META_SOURCE_TURNS, MNEMO_META_VER,
};
use serde_json::{json, Value};

const PW: &str = "v0260-pr1-epistemic-passphrase";

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn fast_cfg(dimensions: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn mnemo_cmd(cwd: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(mnemo_bin())
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("NO_COLOR", "1")
        .env_remove("MNEMO_ATTACH")
        .env_remove("MNEMO_PERSONAL_BRAIN")
        .env_remove("MNEMO_AGENT")
        .env_remove("MNEMO_ROLE")
        .env_remove("CLAUDE_PROJECT_DIR")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("spawn mnemo")
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Alice Tester")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice Tester")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn mcp_rpc_calls(brain: &Path, extra_args: &[&str], reqs: &[Value]) -> Vec<Value> {
    let mut input = String::new();
    for r in reqs {
        input.push_str(&r.to_string());
        input.push('\n');
    }
    let mut cmd = Command::new(mnemo_bin());
    cmd.env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("NO_COLOR", "1")
        .env_remove("MNEMO_ATTACH")
        .env_remove("MNEMO_AGENT")
        .env_remove("MNEMO_ROLE")
        .args(["serve", "--mcp", brain.to_str().unwrap()])
        .args(extra_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn mnemo serve --mcp");
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
    }
    let out = child.wait_with_output().expect("wait mnemo serve --mcp");
    assert!(
        out.status.success(),
        "mnemo serve --mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("utf8")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("json line"))
        .collect()
}

// ---------------------------------------------------------------------------
// 1. Epistemic classifier & backward compatibility (`REV-031.3`)
// ---------------------------------------------------------------------------

#[test]
fn epistemic_classifier_covers_all_states_and_legacy_neutrality() {
    let now = now_secs();

    // (a) Legacy pre-v0.26.0 explicit remember record: zero epistemic / confirmed keys -> Unconfirmed
    let legacy = Memory::new(
        "decision: keep single-file format v9",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    let st = classify_memory(&legacy, now, &[]);
    assert_eq!(st, EpistemicState::Unconfirmed);
    assert_eq!(st.label(), "unconfirmed");
    assert_eq!(st.badge(), "[Unconfirmed]");
    assert!(!st.is_confirmed_fact());
    assert!(!is_confirmed_active(&legacy, now));

    // (b) Explicit hypothesis -> [Hypothesis]
    let mut hyp = legacy.clone();
    hyp.metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
    let st = classify_memory(&hyp, now, &[]);
    assert_eq!(st, EpistemicState::Hypothesis);
    assert_eq!(st.label(), "hypothesis");
    assert_eq!(st.badge(), "[Hypothesis]");

    // (c) Auto-consolidated without confirmation -> [Hypothesis]
    let mut auto = legacy.clone();
    auto.metadata.insert("origin".into(), json!("consolidate"));
    assert_eq!(classify_memory(&auto, now, &[]), EpistemicState::Hypothesis);

    // (d) Confirmed pure policy decision without artifact ref -> [Fact · confirmed by alice]
    let mut policy = legacy.clone();
    policy
        .metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("fact"));
    policy
        .metadata
        .insert(MNEMO_META_CONFIRMED_AT.into(), json!(now));
    policy
        .metadata
        .insert(MNEMO_META_CONFIRMED_BY.into(), json!("alice"));
    policy
        .metadata
        .insert(MNEMO_META_CONFIRMED_VIA.into(), json!("cli"));
    let st = classify_memory(&policy, now, &[]);
    assert!(st.is_confirmed_fact());
    assert_eq!(st.label(), "fact");
    assert_eq!(st.badge(), "[Fact · confirmed by alice]");
    assert!(is_confirmed_active(&policy, now));

    // (e) Confirmed fact WITH artifact ref + source turns -> [Fact | file:src/auth.rs, thread:t1#1..4]
    let mut anchored = policy.clone();
    anchored
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    anchored
        .metadata
        .insert(MNEMO_META_SOURCE_THREAD.into(), json!("t1"));
    anchored
        .metadata
        .insert(MNEMO_META_SOURCE_TURNS.into(), json!("1..4"));
    let st = classify_memory(&anchored, now, &[]);
    assert_eq!(st.badge(), "[Fact | file:src/auth.rs, thread:t1#1..4]");

    // (f) Ref-drifted or expired -> [Stale | drifted]
    let drifted = classify_memory(&anchored, now, &["file missing: src/auth.rs".into()]);
    assert!(matches!(drifted, EpistemicState::Stale { .. }));
    assert_eq!(drifted.badge(), "[Stale | drifted]");
    assert!(!drifted.is_confirmed_fact());

    let mut expired = anchored.clone();
    expired.created_at = now - 3600;
    expired.ttl_secs = Some(60);
    let exp_st = classify_memory(&expired, now, &[]);
    assert!(matches!(exp_st, EpistemicState::Stale { .. }));
    assert!(!is_confirmed_active(&expired, now));

    // (g) Superseded -> [Superseded]
    let mut sup = anchored.clone();
    sup.metadata
        .insert("_mnemo.superseded_by".into(), json!("01JABCDEF"));
    let sup_st = classify_memory(&sup, now, &[]);
    assert_eq!(
        sup_st,
        EpistemicState::Superseded {
            by: Some("01JABCDEF".into())
        }
    );
    assert_eq!(sup_st.badge(), "[Superseded]");
    assert!(!is_confirmed_active(&sup, now));

    // (h) Unknown gap variant -> [Unknown]
    assert_eq!(EpistemicState::Unknown.label(), "unknown");
    assert_eq!(EpistemicState::Unknown.badge(), "[Unknown]");

    // (i) Empty-brain actionable hint helper
    assert_eq!(confirmed_empty_hint(0), None);
    assert_eq!(
        confirmed_empty_hint(5).as_deref(),
        Some("0 confirmed facts; 5 unconfirmed records exist -- run mnemo confirm <id|key>")
    );

    // (j) Repo-aware ref drift classification via `classify_memory_with_repo`
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    run_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/auth.rs"), "pub fn check() {}\n").unwrap();
    run_git(&repo, &["add", "src/auth.rs"]);
    run_git(&repo, &["commit", "-q", "-m", "add auth"]);

    let brain = dir.path().join("drift.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    let mut rec = Memory::new(
        "auth module validates JWT signatures",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    rec.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    let id = db.remember(rec).unwrap();
    let confirmed = db
        .confirm_memory(&id.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();
    let st_ok = db
        .classify_memory_with_repo(&confirmed, Some(&repo))
        .unwrap();
    assert!(st_ok.is_confirmed_fact());

    // Delete the referenced file -> classifier marks Stale.
    std::fs::remove_file(repo.join("src/auth.rs")).unwrap();
    let st_drifted = db
        .classify_memory_with_repo(&confirmed, Some(&repo))
        .unwrap();
    assert!(matches!(st_drifted, EpistemicState::Stale { .. }));
    assert_eq!(st_drifted.badge(), "[Stale | drifted]");
}

// ---------------------------------------------------------------------------
// 2. Store `confirm_memory`: ULID/key, refs merge, CRDT HLC/ver, refusals
// ---------------------------------------------------------------------------

#[test]
fn store_confirm_memory_promotes_stamps_crdt_and_refuses_non_facts() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("confirm.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.set_author(Some("worker-a".into()));

    // Keyed fact with an existing ref -> confirm by key, merge extra ref (deduped)
    let mut f1 = Memory::new(
        "Use Argon2id for passphrase key derivation",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    f1.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/crypto.rs"]));
    let (id1, _) = db.remember_keyed(f1, "decision.kdf").unwrap();
    let before = db.get(&id1).unwrap();
    let hlc_before = before
        .metadata
        .get(MNEMO_META_HLC)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let ver_before = before
        .metadata
        .get(MNEMO_META_VER)
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let confirmed = db
        .confirm_memory(
            "decision.kdf",
            ConfirmOpts::via("cli")
                .by("planner-a")
                .refs(vec!["file:src/crypto.rs".into(), "pr:42".into()]),
        )
        .unwrap();
    assert_eq!(confirmed.id, id1);
    assert_eq!(
        confirmed
            .metadata
            .get(MNEMO_META_EPISTEMIC)
            .and_then(Value::as_str),
        Some("fact")
    );
    assert_eq!(
        confirmed
            .metadata
            .get(MNEMO_META_CONFIRMED_BY)
            .and_then(Value::as_str),
        Some("planner-a")
    );
    assert_eq!(
        confirmed
            .metadata
            .get(MNEMO_META_CONFIRMED_VIA)
            .and_then(Value::as_str),
        Some("cli")
    );
    assert!(confirmed
        .metadata
        .get(MNEMO_META_CONFIRMED_AT)
        .and_then(Value::as_i64)
        .is_some());
    assert_eq!(
        confirmed.metadata.get(MNEMO_META_REFS),
        Some(&json!(["file:src/crypto.rs", "pr:42"]))
    );
    // CRDT HLC & ver must advance.
    let hlc_after = confirmed
        .metadata
        .get(MNEMO_META_HLC)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let ver_after = confirmed
        .metadata
        .get(MNEMO_META_VER)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    assert_ne!(ver_after, ver_before, "CRDT ver must change on confirm");
    assert!(hlc_after > hlc_before, "CRDT hlc must advance on confirm");

    // Supersede decision.kdf -> confirming the old superseded ULID must be refused!
    let f1_v2 = Memory::new(
        "Use Argon2id with m=64MiB",
        MemoryType::Semantic,
        vec![0.9, 0.1, 0.0, 0.0],
    );
    let (id1_v2, _) = db.remember_keyed(f1_v2, "decision.kdf").unwrap();
    assert_ne!(id1_v2, id1);
    let err_sup = db
        .confirm_memory(&id1.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err();
    assert!(
        err_sup.to_string().contains("superseded"),
        "expected superseded refusal, got: {err_sup}"
    );

    // Deleted record must be refused (NotFound).
    let del_id = db
        .remember(Memory::new(
            "ephemeral note",
            MemoryType::Episodic,
            vec![0.0, 1.0, 0.0, 0.0],
        ))
        .unwrap();
    db.delete(&del_id).unwrap();
    assert!(db
        .confirm_memory(&del_id.to_string(), ConfirmOpts::via("cli"))
        .is_err());

    // System non-fact kinds must ALL be refused:
    // 1. essence
    let ess_id = db
        .essence_add(
            EssenceScope::Project,
            EssenceSection::State,
            "v0.26.0 in flight",
            None,
        )
        .unwrap();
    assert!(db
        .confirm_memory(&ess_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err()
        .to_string()
        .contains("non-fact system record"));

    // 2. task
    let mut spec = TaskSpec::new("ship pr1");
    spec.role = Some("worker".into());
    let (task, _) = db.task_add(&spec).unwrap();
    assert!(db
        .confirm_memory(&task.id.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err()
        .to_string()
        .contains("non-fact system record"));

    // 3. finding
    let finding = db
        .finding_add(&FindingSpec::new(
            "RB-099.1",
            "CORRECTNESS",
            "LOW",
            "test finding",
        ))
        .unwrap();
    assert!(db
        .confirm_memory(&finding.record_id.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err()
        .to_string()
        .contains("non-fact system record"));

    // 4. message
    let msg = db
        .post("planner-a", "DONE: test", "", &[], None, None, None)
        .unwrap();
    assert!(db
        .confirm_memory(&msg.id.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err()
        .to_string()
        .contains("non-fact system record"));

    // 5. turn
    let ingest = db
        .ingest_thread_with_vectors(
            "thread-1",
            &[ThreadTurn {
                turn_id: "turn-1".into(),
                role: "user".into(),
                content: "hello world".into(),
                timestamp: Some(now_secs()),
            }],
            &[vec![0.0, 0.0, 1.0, 0.0]],
        )
        .unwrap();
    assert_eq!(ingest.added_records, 1);
    let turns = db.memories().unwrap();
    let turn_rec = turns
        .iter()
        .find(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("turn"))
        .expect("turn record");
    assert!(db
        .confirm_memory(&turn_rec.id.to_string(), ConfirmOpts::via("cli"))
        .unwrap_err()
        .to_string()
        .contains("non-fact system record"));
}

// ---------------------------------------------------------------------------
// 3. Strictly opt-in `confirm_from_commit` (`REV-031.4`)
// ---------------------------------------------------------------------------

#[test]
fn confirm_from_commit_promotes_only_explicit_mnemo_ref_trailers() {
    assert_eq!(
        parse_commit_trailers(
            "feat: auth\n\nMnemo-Ref: decision.auth, 01JXYZ\nMnemo-Ref: decision.auth\n"
        ),
        vec!["decision.auth".to_string(), "01JXYZ".to_string()]
    );

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    run_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/auth.rs"), "// v1\n").unwrap();
    std::fs::write(repo.join("src/billing.rs"), "// v1\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "initial"]);

    // Modify BOTH src/auth.rs and src/billing.rs, but name ONLY decision.auth in Mnemo-Ref trailer!
    std::fs::write(repo.join("src/auth.rs"), "// v2\n").unwrap();
    std::fs::write(repo.join("src/billing.rs"), "// v2\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(
        &repo,
        &[
            "commit",
            "-q",
            "-m",
            "feat: harden auth\n\nMnemo-Ref: decision.auth\n",
        ],
    );
    let short_sha = run_git(&repo, &["rev-parse", "--short", "HEAD"]);

    let brain = dir.path().join("trailers.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();

    let mut auth_mem = Memory::new(
        "Auth tokens rotate every 15 minutes",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    auth_mem
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    let (auth_id, _) = db.remember_keyed(auth_mem, "decision.auth").unwrap();

    let mut billing_mem = Memory::new(
        "Billing retries use exponential backoff",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    billing_mem
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/billing.rs"]));
    let (billing_id, _) = db.remember_keyed(billing_mem, "decision.billing").unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    // Run via CLI `mnemo confirm <brain> --from-commit HEAD --format json`
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = mnemo_cmd(
        &repo,
        &home,
        &[
            "confirm",
            brain.to_str().unwrap(),
            "--from-commit",
            "HEAD",
            "--format",
            "json",
        ],
    );
    assert!(
        out.status.success(),
        "confirm --from-commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(parsed["promoted"], 1);
    assert_eq!(parsed["records"][0]["id"], auth_id.to_string());
    assert_eq!(parsed["records"][0]["confirmed_via"], "git-commit");

    let mut reopened = Mnemo::open_read_only(&brain, PW).unwrap();
    let auth_after = reopened.get(&auth_id).unwrap();
    let billing_after = reopened.get(&billing_id).unwrap();
    let now = now_secs();
    assert!(classify_memory(&auth_after, now, &[]).is_confirmed_fact());
    let refs = auth_after
        .metadata
        .get(MNEMO_META_REFS)
        .and_then(Value::as_array)
        .unwrap();
    assert!(
        refs.iter()
            .any(|v| v.as_str() == Some(&format!("git:{short_sha}"))),
        "expected git:{short_sha} in refs: {refs:?}"
    );
    assert_eq!(
        classify_memory(&billing_after, now, &[]),
        EpistemicState::Unconfirmed,
        "unreferenced diff-path record must NOT be implicitly promoted"
    );
}

// ---------------------------------------------------------------------------
// 4. CLI `remember`/`update` (`--epistemic`/`--confirm`), `confirm`, `recall --confirmed`
// ---------------------------------------------------------------------------

#[test]
fn cli_epistemic_write_confirm_and_recall_confirmed_hint() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let brain = dir.path().join("cli.mnemo");

    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.remember(Memory::new(
        "postgres primary pool uses 32 connections",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    ))
    .unwrap();
    let (keyed_id, _) = db
        .remember_keyed(
            Memory::new(
                "postgres failover timeout is 5 seconds",
                MemoryType::Semantic,
                vec![0.9, 0.1, 0.0, 0.0],
            ),
            "decision.pg-timeout",
        )
        .unwrap();
    let mut hyp = Memory::new(
        "postgres read replicas might help latency",
        MemoryType::Semantic,
        vec![0.8, 0.2, 0.0, 0.0],
    );
    hyp.metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
    db.remember(hyp).unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    // (a) Conflicting --epistemic hypothesis --confirm must fail.
    let bad = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "update",
            brain.to_str().unwrap(),
            &keyed_id.to_string(),
            "--epistemic",
            "hypothesis",
            "--confirm",
        ],
    );
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("conflicts"));

    // (b) `recall --confirmed` on unconfirmed brain -> 0 hits + actionable 1-line hint!
    let empty_table = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "recall",
            brain.to_str().unwrap(),
            "--keywords",
            "postgres",
            "--confirmed",
            "--no-track",
        ],
    );
    assert!(
        empty_table.status.success(),
        "{}",
        String::from_utf8_lossy(&empty_table.stderr)
    );
    let stdout = String::from_utf8_lossy(&empty_table.stdout);
    assert!(
        stdout.contains(
            "0 confirmed facts; 3 unconfirmed records exist -- run mnemo confirm <id|key>"
        ),
        "expected empty-brain hint, got: {stdout}"
    );

    let empty_json = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "recall",
            brain.to_str().unwrap(),
            "--keywords",
            "postgres",
            "--confirmed",
            "--no-track",
            "--format",
            "json",
        ],
    );
    assert!(empty_json.status.success());
    let ej: Value = serde_json::from_slice(&empty_json.stdout).unwrap();
    assert_eq!(ej["count"], 0);
    assert_eq!(
        ej["hint"].as_str(),
        Some("0 confirmed facts; 3 unconfirmed records exist -- run mnemo confirm <id|key>")
    );

    // (c) Confirm `decision.pg-timeout` via CLI `mnemo confirm`
    let conf = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "confirm",
            brain.to_str().unwrap(),
            "decision.pg-timeout",
            "--ref",
            "file:src/db.rs",
            "--by",
            "alice",
            "--format",
            "json",
        ],
    );
    assert!(
        conf.status.success(),
        "{}",
        String::from_utf8_lossy(&conf.stderr)
    );
    let cj: Value = serde_json::from_slice(&conf.stdout).unwrap();
    assert_eq!(cj["id"], keyed_id.to_string());
    assert_eq!(cj["badge"], "[Fact | file:src/db.rs]");
    assert_eq!(cj["confirmed_by"], "alice");
    assert_eq!(cj["confirmed_via"], "cli");

    // (d) `recall --confirmed` now returns ONLY the confirmed fact!
    let ok_json = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "recall",
            brain.to_str().unwrap(),
            "--keywords",
            "postgres",
            "--confirmed",
            "--no-track",
            "--format",
            "json",
        ],
    );
    assert!(ok_json.status.success());
    let oj: Value = serde_json::from_slice(&ok_json.stdout).unwrap();
    assert_eq!(oj["count"], 1);
    assert_eq!(oj["hits"][0]["memory"]["id"], keyed_id.to_string());
    assert!(oj.get("hint").is_none());

    // (e) `update --epistemic hypothesis` demotes the confirmed fact back to [Hypothesis]
    let demote = mnemo_cmd(
        dir.path(),
        &home,
        &[
            "update",
            brain.to_str().unwrap(),
            &keyed_id.to_string(),
            "--epistemic",
            "hypothesis",
        ],
    );
    assert!(
        demote.status.success(),
        "{}",
        String::from_utf8_lossy(&demote.stderr)
    );
    let mut ro = Mnemo::open_read_only(&brain, PW).unwrap();
    let rec = ro.get(&keyed_id).unwrap();
    assert_eq!(
        classify_memory(&rec, now_secs(), &[]),
        EpistemicState::Hypothesis
    );
    let req = RecallRequest::new(vec![])
        .keywords("postgres")
        .confirmed_only(true)
        .track_access(false);
    assert!(ro.recall(&req).unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// 5. MCP `confirm`, `remember`/`update` epistemic/confirm, `recall confirmed`,
//    and `RB-025.2` primary-only refusal
// ---------------------------------------------------------------------------

#[test]
fn mcp_confirm_recall_confirmed_and_primary_only_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("primary.mnemo");
    let personal = dir.path().join("personal.mnemo");

    let mut db = Mnemo::create(&primary, PW, fast_cfg(4)).unwrap();
    db.flush().unwrap();
    db.close().unwrap();

    let mut pdb = Mnemo::create(&personal, PW, fast_cfg(4)).unwrap();
    pdb.remember(Memory::new(
        "personal preference: dark theme",
        MemoryType::Semantic,
        vec![0.0, 0.0, 0.0, 1.0],
    ))
    .unwrap();
    pdb.flush().unwrap();
    pdb.close().unwrap();

    // (a) Single-brain MCP: tools/list, remember (unconfirmed + hypothesis + confirmed),
    // recall confirmed=true (with hint), confirm tool, then recall confirmed=true (hit).
    let resps = mcp_rpc_calls(
        &primary,
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "remember",
                "arguments": {
                    "content": "redis cluster uses 6 shards",
                    "memory_type": "semantic",
                    "vector": [1.0, 0.0, 0.0, 0.0],
                    "key": "decision.redis"
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {
                "name": "remember",
                "arguments": {
                    "content": "redis might need more memory",
                    "memory_type": "semantic",
                    "vector": [0.9, 0.1, 0.0, 0.0],
                    "epistemic": "hypothesis",
                    "confirm": true
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {
                "name": "recall",
                "arguments": {
                    "keywords": "redis",
                    "confirmed": true
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {
                "name": "confirm",
                "arguments": {
                    "id_or_key": "decision.redis",
                    "refs": ["doc:arch-v2"],
                    "by": "reviewer-a"
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
                "name": "recall",
                "arguments": {
                    "keywords": "redis",
                    "confirmed": true
                }
            }}),
            json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {
                "name": "remember",
                "arguments": {
                    "content": "redis uses TLS 1.3 everywhere",
                    "memory_type": "semantic",
                    "vector": [0.8, 0.2, 0.0, 0.0],
                    "confirm": true,
                    "as": "planner-a"
                }
            }}),
        ],
    );

    // tools/list advertises `confirm`
    let tools = resps[1]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "confirm"));

    // id 4: conflicting epistemic=hypothesis + confirm=true rejected with INVALID_PARAMS (-32602)
    assert_eq!(resps[3]["error"]["code"], -32602);

    // id 5: recall confirmed=true on unconfirmed brain returns empty hits + 1-line hint
    let r5_text = resps[4]["result"]["content"][0]["text"].as_str().unwrap();
    let r5_json: Value = serde_json::from_str(r5_text).unwrap();
    assert_eq!(r5_json["hits"].as_array().unwrap().len(), 0);
    assert_eq!(
        r5_json["hint"].as_str(),
        Some("0 confirmed facts; 1 unconfirmed records exist -- run mnemo confirm <id|key>")
    );

    // id 6: confirm succeeded with confirmed_via="mcp"
    let r6_text = resps[5]["result"]["content"][0]["text"].as_str().unwrap();
    let r6_json: Value = serde_json::from_str(r6_text).unwrap();
    assert_eq!(r6_json["confirmed_via"], "mcp");
    assert_eq!(r6_json["confirmed_by"], "reviewer-a");
    assert_eq!(r6_json["badge"], "[Fact | doc:arch-v2]");

    // id 7: recall confirmed=true now returns the confirmed record!
    let r7_text = resps[6]["result"]["content"][0]["text"].as_str().unwrap();
    let r7_json: Value = serde_json::from_str(r7_text).unwrap();
    assert_eq!(r7_json.as_array().unwrap().len(), 1);
    assert_eq!(r7_json[0]["content"], "redis cluster uses 6 shards");

    // id 8: remember with confirm=true wrote confirmed_via="mcp" and confirmed_by="planner-a"
    let r8_text = resps[7]["result"]["content"][0]["text"].as_str().unwrap();
    let r8_json: Value = serde_json::from_str(r8_text).unwrap();
    let r8_id = r8_json["id"].as_str().unwrap();
    let mut ro = Mnemo::open_read_only(&primary, PW).unwrap();
    let m8 = ro
        .get(&mnemo_engine::Ulid::from_string(r8_id).unwrap())
        .unwrap();
    assert_eq!(
        m8.metadata
            .get(MNEMO_META_CONFIRMED_VIA)
            .and_then(Value::as_str),
        Some("mcp")
    );
    assert_eq!(
        m8.metadata
            .get(MNEMO_META_CONFIRMED_BY)
            .and_then(Value::as_str),
        Some("planner-a")
    );
    drop(ro);

    // (b) Attached MCP server: `confirm` with non-primary `brain: "personal"`
    // MUST be rejected with INVALID_PARAMS (-32602) (`RB-025.2`).
    let attach_spec = format!("personal:{}:rw", personal.display());
    let attached_resps = mcp_rpc_calls(
        &primary,
        &["--attach", &attach_spec],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "confirm",
                "arguments": {
                    "id_or_key": "decision.redis",
                    "brain": "personal"
                }
            }}),
        ],
    );
    assert_eq!(
        attached_resps[1]["error"]["code"], -32602,
        "confirm must reject non-primary brain with INVALID_PARAMS: {:?}",
        attached_resps[1]
    );
    assert!(attached_resps[1]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("primary-only"));
}

// ---------------------------------------------------------------------------
// 6. Polish fix (a): `doctor` `essence_freshness` check (`REV-023.2`)
// ---------------------------------------------------------------------------

#[test]
fn doctor_essence_freshness_warns_only_when_stale_with_newer_activity_and_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("essence_doctor.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();

    // (a) No project essence -> Ok
    let r0 = db.doctor(&DoctorOptions::default()).unwrap();
    let c0 = r0
        .checks
        .iter()
        .find(|c| c.id == "essence_freshness")
        .expect("essence_freshness check present");
    assert_eq!(c0.status, DoctorStatus::Ok);

    // (b) Fresh project essence `state` -> Ok, and strictly read-only (wal_seq unchanged)
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::State,
        "v0.26.0 active",
        None,
    )
    .unwrap();
    db.flush().unwrap();
    db.close().unwrap();
    let bytes_before = std::fs::read(&brain).unwrap();
    let mut ro = Mnemo::open_read_only(&brain, PW).unwrap();
    let r1 = ro.doctor(&DoctorOptions::default()).unwrap();
    ro.close().unwrap();
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        bytes_before,
        "doctor must be strictly read-only"
    );
    let c1 = r1
        .checks
        .iter()
        .find(|c| c.id == "essence_freshness")
        .unwrap();
    assert_eq!(c1.status, DoctorStatus::Ok);
}

// ---------------------------------------------------------------------------
// 7. Polish fix (b): `MNEMO_PERSONAL_BRAIN` under a symlinked ancestor dir
//    succeeds while default `~/.mnemo/personal.mnemo` still refuses symlinks
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn personal_brain_env_allows_symlink_ancestor_while_default_still_refuses() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let real_tmp = dir.path().join("private_tmp");
    let link_tmp = dir.path().join("tmp_link");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&real_tmp).unwrap();
    symlink(&real_tmp, &link_tmp).unwrap();

    // (a) Explicit MNEMO_PERSONAL_BRAIN=<symlink_dir>/personal.mnemo (like macOS /tmp/personal.mnemo)
    //     MUST succeed!
    let env_brain = link_tmp.join("personal.mnemo");
    let ok = Command::new(mnemo_bin())
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("MNEMO_PERSONAL_BRAIN", &env_brain)
        .env("NO_COLOR", "1")
        .args(["init", "--personal"])
        .stdin(Stdio::null())
        .output()
        .expect("mnemo init --personal with symlink ancestor");
    assert!(
        ok.status.success(),
        "MNEMO_PERSONAL_BRAIN under symlinked ancestor should succeed, stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(real_tmp.join("personal.mnemo").is_file());

    // (b) Explicit MNEMO_PERSONAL_BRAIN=<symlink_dir>/nested/personal.mnemo MUST also succeed!
    let nested_env_brain = link_tmp.join("nested").join("personal.mnemo");
    let ok_nested = Command::new(mnemo_bin())
        .current_dir(dir.path())
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env("MNEMO_PERSONAL_BRAIN", &nested_env_brain)
        .env("NO_COLOR", "1")
        .args(["init", "--personal"])
        .stdin(Stdio::null())
        .output()
        .expect("mnemo init --personal nested");
    assert!(
        ok_nested.status.success(),
        "nested MNEMO_PERSONAL_BRAIN under symlinked ancestor should succeed, stderr: {}",
        String::from_utf8_lossy(&ok_nested.stderr)
    );
    assert!(real_tmp.join("nested").join("personal.mnemo").is_file());

    // (c) Default ~/.mnemo/personal.mnemo where ~/.mnemo is a symlink MUST STILL be refused (RB-011.2)!
    let default_target = dir.path().join("evil_target");
    std::fs::create_dir_all(&default_target).unwrap();
    symlink(&default_target, home.join(".mnemo")).unwrap();
    let refused = mnemo_cmd(dir.path(), &home, &["init", "--personal"]);
    assert!(
        !refused.status.success(),
        "default ~/.mnemo symlink must still be refused"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("symbolic link"),
        "expected symlink refusal error, got: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
}
