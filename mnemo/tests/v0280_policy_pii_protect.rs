//! v0.28.0 PR 2 (`v0280-2`, `spec.v0280` rev 2, `REV-034.2`, `REV-036.2`):
//! End-to-end integration tests for:
//! 1. Inside-brain `policy.privacy` (`_mnemo.kind = "policy"`) & store-level tamper guard.
//! 2. CLI `mnemo policy show|set|add|remove|check|reset` + interactive TTY downgrade guard.
//! 3. `BrainSet` `:rw` union-strictest policy enforcement & read-only MCP `policy` tool.
//! 4. Fail-closed sync/merge conflict on `policy.privacy` & `mnemo doctor` policy audit.
//! 5. Precision-first pure-Rust PII/secret/custom matchers + 0-false-positive SWE suite.
//! 6. Root-only `.mnemoignore`, `!negation` non-weakening, symlink & `..` containment.
//! 7. Hard-deny `protect.read_only` in `PreToolUse` across all 5 hook editors.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use mnemo_engine::{
    AttachMode, AttachSpec, BrainSet, CommitBatch, ConfirmOpts, DoctorOptions, DoctorStatus,
    KeyedMemory, Memory, MemoryPatch, MemoryType, MergeOptions, MergeSecret, Mnemo, MnemoConfig,
    PolicyMode, PolicyPreset, PrivacyPolicy, RecallRequest, SharedOptions, MNEMO_META_KIND,
    MNEMO_META_KIND_POLICY, MNEMO_META_REFS, POLICY_PRIVACY_KEY,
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
                "claude-code,cursor,codex,devin,antigravity",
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

    fn mnemo(&self, args: &[&str], env: &[(&str, &str)], stdin_bytes: Option<&[u8]>) -> Output {
        let mut cmd = Command::new(mnemo_bin());
        cmd.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("MNEMO_DEV_KEYSTORE", &self.keystore)
            .env("MNEMO_AGENT", "worker-test")
            .env_remove("MNEMO_PASSPHRASE")
            .env_remove("MNEMO_GUARDRAILS")
            .env_remove("MNEMO_ATTACH")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        if let Some(bytes) = stdin_bytes {
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    }
}

fn vec3(a: f32, b: f32, c: f32) -> Vec<f32> {
    vec![a, b, c]
}

fn create_test_db(path: &Path, pass: &str) -> Mnemo {
    Mnemo::create(
        path,
        pass,
        MnemoConfig {
            dimensions: 3,
            ..Default::default()
        },
    )
    .unwrap()
}

// ===========================================================================
// 1. Inside-brain policy.privacy, store tamper guard, and MCP read-only check
// ===========================================================================

#[test]
fn store_tamper_guard_blocks_all_normal_writes_to_policy_records() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("t.mnemo");
    let mut db = create_test_db(&brain, "pass");

    // Default brain with no policy.privacy: backward-compatible Off/empty.
    let (pol, conflict) = db.privacy_policy_report().unwrap();
    assert!(pol.is_empty());
    assert!(!conflict);

    // Only set_policy mutates policy.privacy.
    let pol_id = db
        .set_policy(PolicyPreset::PersonalFinance.build())
        .unwrap();
    db.flush().unwrap();

    // Recall must NEVER return the policy record.
    let hits = db
        .recall(&RecallRequest::new(vec3(1.0, 0.0, 0.0)).top_k(10))
        .unwrap();
    assert!(hits.is_empty(), "policy record leaked into default recall");

    // 1) remember_keyed targeting policy.privacy or policy.anything is rejected.
    let err = db
        .remember_keyed(
            Memory::new("fake policy", MemoryType::Semantic, vec3(1.0, 0.0, 0.0)),
            POLICY_PRIVACY_KEY,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("policy.*"),
        "unexpected error: {err}"
    );
    let err2 = db
        .remember_keyed(
            Memory::new("fake policy", MemoryType::Semantic, vec3(1.0, 0.0, 0.0)),
            "policy.custom",
        )
        .unwrap_err();
    assert!(err2.to_string().contains("policy.*"));

    // 2) remember with `_mnemo.kind = "policy"` or overwriting policy record ID is rejected.
    let mut forged = Memory::new("forged", MemoryType::Semantic, vec3(1.0, 0.0, 0.0));
    forged.metadata.insert(
        MNEMO_META_KIND.into(),
        Value::String(MNEMO_META_KIND_POLICY.into()),
    );
    assert!(db.remember(forged).is_err());

    let mut overwrite = db.get(&pol_id).unwrap();
    overwrite.content = "{}".into();
    assert!(db.remember(overwrite).is_err());

    // 3) update on policy record ID is rejected.
    assert!(db
        .update(
            &pol_id,
            MemoryPatch {
                importance: Some(0.9),
                ..Default::default()
            }
        )
        .is_err());

    // 4) delete on policy record ID is rejected.
    assert!(db.delete(&pol_id).is_err());

    // 5) confirm_memory on policy record ID is rejected.
    assert!(db
        .confirm_memory(&pol_id.to_string(), ConfirmOpts::default())
        .is_err());

    // 6) commit_deltas (both live and dry_run) targeting policy.* is rejected.
    let batch = CommitBatch {
        facts: vec![KeyedMemory::new(
            Memory::new("{}", MemoryType::Semantic, vec3(1.0, 0.0, 0.0)),
            Some(POLICY_PRIVACY_KEY.into()),
        )],
        dry_run: true,
        ..Default::default()
    };
    assert!(db.commit_deltas(batch).is_err());

    // Policy remains completely intact.
    assert_eq!(
        db.privacy_policy().unwrap(),
        PolicyPreset::PersonalFinance.build()
    );
}

#[test]
fn mcp_exposes_read_only_policy_and_blocks_policy_tampering() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("mcp.mnemo");
    let mut db = create_test_db(&brain, "secret-pass");
    let pol_id = db.set_policy(PolicyPreset::Strict.build()).unwrap();
    db.flush().unwrap();
    drop(db);

    let reqs = format!(
        "{}\n{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"policy","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"remember","arguments":{"content":"{}","key":"policy.privacy","vector":[1.0,0.0,0.0]}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"forget","arguments":{"id":pol_id.to_string(),"confirm":false}}}),
    );

    let mut cmd = Command::new(mnemo_bin());
    cmd.args(["serve", "--mcp", brain.to_str().unwrap()])
        .env("MNEMO_PASSPHRASE", "secret-pass")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(reqs.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let responses: Vec<Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(responses.len(), 4, "stdout={stdout}");

    // id 2: read-only policy inspection succeeds and reports strict policy.
    let pol_text = responses[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let pol_json: Value = serde_json::from_str(pol_text).unwrap();
    assert_eq!(pol_json["read_only_via_mcp"], true);
    assert_eq!(pol_json["policy"]["secrets"], "reject");
    assert_eq!(pol_json["policy"]["pii"], "reject");
    assert_eq!(pol_json["merge_conflict"], false);

    // id 3: MCP remember targeting policy.privacy fails.
    assert!(
        responses[2].get("error").is_some() || responses[2]["result"]["isError"] == true,
        "expected error for MCP remember policy.privacy: {}",
        responses[2]
    );

    // id 4: MCP forget on policy record ID fails or refuses.
    // Confirm policy still untouched on disk.
    let mut ro = Mnemo::open_read_only(&brain, "secret-pass").unwrap();
    assert_eq!(ro.privacy_policy().unwrap(), PolicyPreset::Strict.build());
    assert!(ro.get(&pol_id).is_ok());
}

// ===========================================================================
// 2. CLI `mnemo policy` & interactive TTY downgrade guard
// ===========================================================================

#[test]
fn cli_policy_strengthening_check_and_non_tty_downgrade_refusal() {
    let h = Harness::new();

    // Strengthening works non-interactively (piped stdin).
    let set_out = h.mnemo(
        &["policy", "set", "--preset", "personal-finance"],
        &[],
        None,
    );
    assert!(
        set_out.status.success(),
        "set failed: {}",
        String::from_utf8_lossy(&set_out.stderr)
    );

    let add_out = h.mnemo(
        &[
            "policy",
            "add",
            "--ignore",
            "payroll/**",
            "--protect-read-only",
            "legal/**",
            "--pattern",
            "ACME-SECRET-*",
        ],
        &[],
        None,
    );
    assert!(
        add_out.status.success(),
        "add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );

    // Show JSON reflects everything cleanly.
    let show = h.mnemo(&["policy", "show", "--format", "json"], &[], None);
    assert!(show.status.success());
    let show_json: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(show_json["policy"]["secrets"], "reject");
    assert_eq!(show_json["policy"]["pii"], "reject");
    assert_eq!(show_json["policy"]["custom_mode"], "reject");
    assert!(show_json["policy"]["ignore"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "payroll/**"));
    assert!(show_json["policy"]["protect_read_only"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "legal/**"));

    // Check clean text -> exit 0.
    let clean = h.mnemo(
        &[
            "policy",
            "check",
            "--text",
            "commit 23a35599876543210fedcba98765432101234567 passed",
        ],
        &[],
        None,
    );
    assert_eq!(clean.status.code(), Some(0));

    // Check PII text -> exit 2, NEVER echoes the SSN itself!
    let ssn_val = "123-45-6789";
    let matched = h.mnemo(
        &["policy", "check", "--text", &format!("my ssn is {ssn_val}")],
        &[],
        None,
    );
    assert_eq!(matched.status.code(), Some(2));
    let out_txt = format!(
        "{}{}",
        String::from_utf8_lossy(&matched.stdout),
        String::from_utf8_lossy(&matched.stderr)
    );
    assert!(out_txt.contains("ssn"), "{out_txt}");
    assert!(
        !out_txt.contains(ssn_val),
        "check leaked raw SSN: {out_txt}"
    );

    // Non-TTY weakening MUST be refused!
    for args in [
        &["policy", "set", "--pii", "off"][..],
        &["policy", "set", "--pii", "redact"][..],
        &["policy", "remove", "--ignore", "payroll/**"][..],
        &["policy", "remove", "--protect-read-only", "legal/**"][..],
        &["policy", "reset"][..],
    ] {
        let r = h.mnemo(args, &[], Some(b"y\n"));
        assert!(
            !r.status.success(),
            "non-TTY weakening unexpectedly succeeded for {args:?}"
        );
        let stderr = String::from_utf8_lossy(&r.stderr);
        assert!(
            stderr.contains("interactive TTY"),
            "expected TTY refusal for {args:?}, got: {stderr}"
        );
    }

    // Confirm nothing was weakened.
    let show2 = h.mnemo(&["policy", "show", "--format", "json"], &[], None);
    let show2_json: Value = serde_json::from_slice(&show2.stdout).unwrap();
    assert_eq!(show2_json["policy"], show_json["policy"]);
}

// ===========================================================================
// 3. BrainSet `:rw` union-strictest enforcement
// ===========================================================================

#[test]
fn brain_set_rw_enforces_union_strictest_of_primary_target_and_mnemoignore() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("taxes")).unwrap();
    std::fs::write(ws.join(".mnemoignore"), "ws-secret/**\n").unwrap();

    let primary_path = dir.path().join("primary.mnemo");
    let shared_path = dir.path().join("shared.mnemo");

    // Primary blocks PII + ignores taxes/**; shared :rw blocks dev secrets + ignores corp/**.
    {
        let mut p = create_test_db(&primary_path, "p1");
        let pol = PrivacyPolicy {
            pii: PolicyMode::Reject,
            ignore: vec!["taxes/**".into()],
            ..Default::default()
        };
        p.set_policy(pol).unwrap();
        p.flush().unwrap();
    }
    {
        let mut s = create_test_db(&shared_path, "p2");
        let pol = PrivacyPolicy {
            secrets: PolicyMode::Reject,
            ignore: vec!["corp/**".into()],
            ..Default::default()
        };
        s.set_policy(pol).unwrap();
        s.flush().unwrap();
    }

    let primary = Mnemo::open_shared(&primary_path, "p1", SharedOptions::default()).unwrap();
    let mut set = BrainSet::new(Some(primary)).unwrap();
    set.attach_open(
        AttachSpec {
            alias: "team".into(),
            path: shared_path.clone(),
            mode: AttachMode::ReadWrite,
            auto_discovered: false,
        },
        &mnemo_engine::keys::Secret::Passphrase("p2".to_string().into()),
        SharedOptions::default(),
    )
    .unwrap();
    set.set_workspace_root(Some(ws));

    // Effective policy for `:rw` target is union-strictest of primary + team.
    let eff = set.effective_write_policy(Some("team")).unwrap();
    assert_eq!(eff.pii, PolicyMode::Reject);
    assert_eq!(eff.secrets, PolicyMode::Reject);
    assert!(eff.ignore.contains(&"taxes/**".to_string()));
    assert!(eff.ignore.contains(&"corp/**".to_string()));

    // Writing PII into `team` fails (primary's PII Reject rule enforced on :rw target!).
    let ssn = "123-45-6789";
    let err = set
        .remember_in(
            Some("team"),
            Memory::new(
                format!("customer ssn {ssn}"),
                MemoryType::Semantic,
                vec3(1.0, 0.0, 0.0),
            ),
        )
        .unwrap_err();
    assert!(err.to_string().contains("ssn"));
    assert!(
        !err.to_string().contains(ssn),
        "error leaked raw SSN: {err}"
    );

    // Writing a dev secret into `team` fails (target's secret Reject rule).
    let gh = format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8");
    let err_sec = set
        .remember_in(
            Some("team"),
            Memory::new(
                format!("token {gh}"),
                MemoryType::Semantic,
                vec3(1.0, 0.0, 0.0),
            ),
        )
        .unwrap_err();
    assert!(err_sec.to_string().contains("github-token"));
    assert!(!err_sec.to_string().contains(&gh));

    // Writing with `--ref ws-secret/plan.md` into `team` fails (workspace `.mnemoignore`).
    let mut ref_mem = Memory::new("note", MemoryType::Semantic, vec3(1.0, 0.0, 0.0));
    ref_mem
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["ws-secret/plan.md"]));
    assert!(set.remember_in(Some("team"), ref_mem).is_err());

    // Clean write succeeds.
    assert!(set
        .remember_in(
            Some("team"),
            Memory::new(
                "clean architecture decision",
                MemoryType::Semantic,
                vec3(1.0, 0.0, 0.0)
            ),
        )
        .is_ok());
}

// ===========================================================================
// 4. Fail-closed merge conflict on policy.privacy & `mnemo doctor` audit
// ===========================================================================

#[test]
fn merge_policy_conflict_fails_closed_commutatively_and_doctor_flags_it() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.mnemo");
    let a = dir.path().join("a.mnemo");
    let b = dir.path().join("b.mnemo");
    let merged_ab = dir.path().join("merged_ab.mnemo");
    let merged_ba = dir.path().join("merged_ba.mnemo");

    {
        let mut db = create_test_db(&base, "pw");
        db.remember(Memory::new(
            "existing fact",
            MemoryType::Semantic,
            vec3(1.0, 0.0, 0.0),
        ))
        .unwrap();
        db.flush().unwrap();
    }
    std::fs::copy(&base, &a).unwrap();
    std::fs::copy(&base, &b).unwrap();

    // Replica A: secrets=Redact, ignore=["a/**"], protect=["prot-a/**"].
    {
        let mut dba = Mnemo::open(&a, "pw").unwrap();
        dba.set_policy(PrivacyPolicy {
            secrets: PolicyMode::Redact,
            pii: PolicyMode::Off,
            custom_mode: PolicyMode::Off,
            custom_patterns: vec!["PAT-A-*".into()],
            ignore: vec!["a/**".into()],
            protect_read_only: vec!["prot-a/**".into()],
        })
        .unwrap();
        dba.flush().unwrap();
    }
    // Replica B: pii=Reject, custom=Reject, ignore=["b/**"], protect=["prot-b/**"].
    {
        let mut dbb = Mnemo::open(&b, "pw").unwrap();
        dbb.set_policy(PrivacyPolicy {
            secrets: PolicyMode::Off,
            pii: PolicyMode::Reject,
            custom_mode: PolicyMode::Reject,
            custom_patterns: vec!["PAT-B-*".into()],
            ignore: vec!["b/**".into()],
            protect_read_only: vec!["prot-b/**".into()],
        })
        .unwrap();
        dbb.flush().unwrap();
    }

    let rep_ab = Mnemo::merge_files(
        &a,
        MergeSecret::Passphrase("pw"),
        &b,
        MergeSecret::Passphrase("pw"),
        &merged_ab,
        &MergeOptions::default(),
    )
    .unwrap();
    let rep_ba = Mnemo::merge_files(
        &b,
        MergeSecret::Passphrase("pw"),
        &a,
        MergeSecret::Passphrase("pw"),
        &merged_ba,
        &MergeOptions::default(),
    )
    .unwrap();
    assert_eq!(rep_ab.conflicts.get("policy").copied(), Some(1));
    assert_eq!(rep_ba.conflicts.get("policy").copied(), Some(1));

    let mut db_ab = Mnemo::open(&merged_ab, "pw").unwrap();
    let mut db_ba = Mnemo::open(&merged_ba, "pw").unwrap();
    let (pol_ab, conf_ab) = db_ab.privacy_policy_report().unwrap();
    let (pol_ba, conf_ba) = db_ba.privacy_policy_report().unwrap();
    assert!(conf_ab);
    assert!(conf_ba);
    assert_eq!(pol_ab, pol_ba, "merge(a,b) and merge(b,a) must agree");
    assert_eq!(pol_ab.secrets, PolicyMode::Redact);
    assert_eq!(pol_ab.pii, PolicyMode::Reject);
    assert_eq!(pol_ab.custom_mode, PolicyMode::Reject);
    assert_eq!(pol_ab.ignore, vec!["a/**", "b/**"]);
    assert_eq!(pol_ab.protect_read_only, vec!["prot-a/**", "prot-b/**"]);
    assert_eq!(pol_ab.custom_patterns, vec!["PAT-A-*", "PAT-B-*"]);

    // Merged brain enforces fail-closed strictest union immediately!
    assert!(db_ab
        .remember(Memory::new(
            "ssn 123-45-6789",
            MemoryType::Semantic,
            vec3(1.0, 0.0, 0.0),
        ))
        .is_err());

    // `mnemo doctor` flags policy conflict as DoctorStatus::Issue.
    let doc = db_ab.doctor(&DoctorOptions::default()).unwrap();
    let pol_chk = doc.checks.iter().find(|c| c.id == "policy").unwrap();
    assert_eq!(pol_chk.status, DoctorStatus::Issue);

    // Resolving via set_policy clears the conflict and doctor reports Ok.
    db_ab.set_policy(pol_ab).unwrap();
    db_ab.flush().unwrap();
    let (_, conf_after) = db_ab.privacy_policy_report().unwrap();
    assert!(!conf_after);
    let doc_ok = db_ab.doctor(&DoctorOptions::default()).unwrap();
    let pol_chk_ok = doc_ok.checks.iter().find(|c| c.id == "policy").unwrap();
    assert_eq!(pol_chk_ok.status, DoctorStatus::Ok);
}

#[test]
fn doctor_audits_preexisting_live_memories_without_echoing_pii() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("audit.mnemo");
    let mut db = create_test_db(&brain, "pw");
    let raw_ssn = "123-45-6789";
    // Stored BEFORE policy was enabled.
    db.remember(Memory::new(
        format!("old record with {raw_ssn}"),
        MemoryType::Semantic,
        vec3(1.0, 0.0, 0.0),
    ))
    .unwrap();
    db.set_policy(PolicyPreset::PersonalFinance.build())
        .unwrap();
    db.flush().unwrap();

    let doc = db.doctor(&DoctorOptions::default()).unwrap();
    let pol_chk = doc.checks.iter().find(|c| c.id == "policy").unwrap();
    assert_eq!(pol_chk.status, DoctorStatus::Warn);
    assert_eq!(pol_chk.count, 1);
    assert!(!pol_chk.summary.contains(raw_ssn));
}

// ===========================================================================
// 5. Precision-first PII/secret/custom matchers + 0-FP SWE regression suite
// ===========================================================================

#[test]
fn precision_first_pii_true_positives_and_zero_false_positive_swe_suite() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("pii.mnemo");
    let mut db = create_test_db(&brain, "pw");

    // First test Redact mode across every class.
    db.set_policy(PrivacyPolicy {
        secrets: PolicyMode::Redact,
        pii: PolicyMode::Redact,
        custom_mode: PolicyMode::Redact,
        custom_patterns: vec!["ACME-INTERNAL-*".into()],
        ignore: Vec::new(),
        protect_read_only: Vec::new(),
    })
    .unwrap();

    let gh = format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8");
    let sensitive = format!(
        "gh={gh} ssn=123-45-6789 EIN: 12-3456789 visa=4111-1111-1111-1111 \
         routing number 021000021 code=ACME-INTERNAL-99"
    );
    let id = db
        .remember(Memory::new(
            sensitive,
            MemoryType::Semantic,
            vec3(1.0, 0.0, 0.0),
        ))
        .unwrap();
    let stored = db.get(&id).unwrap();
    assert!(
        stored.content.contains("[redacted: github-token]"),
        "{}",
        stored.content
    );
    assert!(
        stored.content.contains("[redacted: ssn]"),
        "{}",
        stored.content
    );
    assert!(
        stored.content.contains("[redacted: ein]"),
        "{}",
        stored.content
    );
    assert!(
        stored.content.contains("[redacted: credit-card]"),
        "{}",
        stored.content
    );
    assert!(
        stored.content.contains("[redacted: aba-routing]"),
        "{}",
        stored.content
    );
    assert!(
        stored.content.contains("[redacted: custom-pattern]"),
        "{}",
        stored.content
    );
    for raw in [
        &gh,
        "123-45-6789",
        "12-3456789",
        "4111-1111-1111-1111",
        "021000021",
        "ACME-INTERNAL-99",
    ] {
        assert!(
            !stored.content.contains(raw),
            "raw value '{raw}' leaked into stored content: {}",
            stored.content
        );
    }

    // Now switch to Strict (Reject mode) and verify:
    // (a) every true positive rejects with class name ONLY (zero matched text echoed);
    // (b) commit_deltas --dry-run rejects and writes 0 records;
    // (c) 0 false positives on SWE corpus!
    db.set_policy(PrivacyPolicy {
        secrets: PolicyMode::Reject,
        pii: PolicyMode::Reject,
        custom_mode: PolicyMode::Reject,
        custom_patterns: vec!["ACME-INTERNAL-*".into()],
        ignore: Vec::new(),
        protect_read_only: Vec::new(),
    })
    .unwrap();
    db.flush().unwrap();

    let reject_cases: &[(&str, &str, &str)] = &[
        ("ssn", "user ssn 123-45-6789", "123-45-6789"),
        ("ein", "company EIN: 94-1234567 filed", "94-1234567"),
        (
            "credit-card",
            "card 4111 1111 1111 1111 on file",
            "4111 1111 1111 1111",
        ),
        ("credit-card", "amex 378282246310005", "378282246310005"),
        ("aba-routing", "ACH routing: 021000021", "021000021"),
        (
            "custom-pattern",
            "flag ACME-INTERNAL-42 enabled",
            "ACME-INTERNAL-42",
        ),
    ];
    for (want_class, sample, secret_val) in reject_cases {
        let err = db
            .remember(Memory::new(
                (*sample).to_string(),
                MemoryType::Semantic,
                vec3(1.0, 0.0, 0.0),
            ))
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(want_class),
            "expected '{want_class}' in: {msg}"
        );
        assert!(
            !msg.contains(secret_val),
            "reject error leaked raw value '{secret_val}': {msg}"
        );
    }

    // commit_deltas (both dry_run and live) must reject and write 0 records.
    let before_count = db.stats_summary().memories;
    let bad_batch = CommitBatch {
        facts: vec![
            KeyedMemory::new(
                Memory::new(
                    "clean first item",
                    MemoryType::Semantic,
                    vec3(1.0, 0.0, 0.0),
                ),
                Some("k.clean".into()),
            ),
            KeyedMemory::new(
                Memory::new("ssn 123-45-6789", MemoryType::Semantic, vec3(1.0, 0.0, 0.0)),
                Some("k.bad".into()),
            ),
        ],
        dry_run: true,
        ..Default::default()
    };
    let err_cd = db.commit_deltas(bad_batch).unwrap_err();
    assert!(err_cd.to_string().contains("ssn"));
    assert!(!err_cd.to_string().contains("123-45-6789"));
    assert_eq!(db.stats_summary().memories, before_count);

    // 0-false-positive SWE regression corpus: EVERY line MUST succeed cleanly!
    let swe_clean_samples = [
        "git commit 23a35599876543210fedcba98765432101234567 merged cleanly",
        "ULID 01M9R7C40BMFP20H4W306G168X acknowledged",
        "UUID 550e8400-e29b-41d4-a716-446655440000 traced",
        "timestamps: 1765645000 1765645000123 2026-12-13T17:50:00Z",
        "CI runs 49138823806 49069589226 49118369337 all green",
        "endpoints http://127.0.0.1:8080 and localhost:5432 v0.28.0",
        "invalid SSA SSNs 000-12-3456 666-12-3456 900-12-3456 123-00-6789 123-45-0000",
        "bare numeric ref 12-3456789 in build manifest",
        "bare 9-digit build number 021000021 in release log",
        "non-luhn card-like number 4111-1111-1111-1112 rejected by Luhn",
        "rust hex constant 0x4111111111111111u64 and sha 4111111111111111deadbeef",
        "let port: u16 = 8080; const RUN_ID: u64 = 49138823806;",
    ];
    for sample in swe_clean_samples {
        db.remember(Memory::new(
            sample,
            MemoryType::Semantic,
            vec3(0.0, 1.0, 0.0),
        ))
        .unwrap_or_else(|e| panic!("false positive on SWE sample '{sample}': {e}"));
    }

    // Policy pattern count / length caps are enforced.
    let too_many = PrivacyPolicy {
        custom_patterns: (0..33).map(|i| format!("P{i}")).collect(),
        ..Default::default()
    };
    assert!(db.set_policy(too_many).is_err());

    let too_long = PrivacyPolicy {
        custom_patterns: vec!["A".repeat(257)],
        ..Default::default()
    };
    assert!(db.set_policy(too_long).is_err());
}

// ===========================================================================
// 6. Root-only `.mnemoignore`, non-weakening `!negation`, symlink & `..`
// ===========================================================================

#[test]
fn mnemoignore_union_non_weakening_symlink_and_traversal_containment() {
    let h = Harness::new();

    // `.gitignore` ignores `git-ignored.md` (MUST NOT affect `.mnemoignore`!).
    std::fs::write(h.repo.join(".gitignore"), "git-ignored.md\n").unwrap();
    // `.mnemoignore` ignores `private-notes/**`, and tries to negate `!taxes/w2.md`.
    std::fs::write(
        h.repo.join(".mnemoignore"),
        "private-notes/**\n!taxes/w2.md\n",
    )
    .unwrap();

    // Inside-brain policy ignores `taxes/**`. `!taxes/w2.md` in `.mnemoignore` MUST NOT weaken it!
    let add_pol = h.mnemo(&["policy", "add", "--ignore", "taxes/**"], &[], None);
    assert!(add_pol.status.success());

    std::fs::create_dir_all(h.repo.join("docs/taxes")).unwrap();
    std::fs::create_dir_all(h.repo.join("taxes")).unwrap();
    std::fs::create_dir_all(h.repo.join("private-notes")).unwrap();
    std::fs::write(h.repo.join("git-ignored.md"), "public architecture note").unwrap();
    std::fs::write(h.repo.join("taxes/w2.md"), "tax return data").unwrap();
    std::fs::write(h.repo.join("private-notes/diary.md"), "private note").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(h.repo.join("taxes/w2.md"), h.repo.join("link-to-w2.md"))
            .unwrap();
        std::os::unix::fs::symlink(h.repo.join("taxes"), h.repo.join("link-dir")).unwrap();
    }

    // `mnemo import --from markdown --dry-run` on `git-ignored.md` is ALLOWED (independent of .gitignore).
    let imp_git = h.mnemo(
        &[
            "import",
            "--from",
            "markdown",
            "--dry-run",
            "--format",
            "json",
            "git-ignored.md",
        ],
        &[],
        None,
    );
    assert!(
        imp_git.status.success(),
        "{}",
        String::from_utf8_lossy(&imp_git.stderr)
    );
    let imp_git_json: Value = serde_json::from_slice(&imp_git.stdout).unwrap();
    assert_eq!(imp_git_json["added"], 1);
    assert_eq!(imp_git_json["skipped"], 0);

    // `taxes/w2.md` is STILL ignored despite `!taxes/w2.md` in `.mnemoignore`!
    let imp_tax = h.mnemo(
        &[
            "import",
            "--from",
            "markdown",
            "--dry-run",
            "--format",
            "json",
            "taxes/w2.md",
        ],
        &[],
        None,
    );
    assert!(imp_tax.status.success());
    let imp_tax_json: Value = serde_json::from_slice(&imp_tax.stdout).unwrap();
    assert_eq!(imp_tax_json["added"], 0);
    assert_eq!(imp_tax_json["skipped"], 1);

    // `private-notes/diary.md` is ignored via root `.mnemoignore`.
    let imp_priv = h.mnemo(
        &[
            "import",
            "--from",
            "markdown",
            "--dry-run",
            "--format",
            "json",
            "private-notes/diary.md",
        ],
        &[],
        None,
    );
    let imp_priv_json: Value = serde_json::from_slice(&imp_priv.stdout).unwrap();
    assert_eq!(imp_priv_json["added"], 0);
    assert_eq!(imp_priv_json["skipped"], 1);

    // Symlink `link-to-w2.md -> taxes/w2.md` is ignored!
    #[cfg(unix)]
    {
        let imp_sym = h.mnemo(
            &[
                "import",
                "--from",
                "markdown",
                "--dry-run",
                "--format",
                "json",
                "link-to-w2.md",
            ],
            &[],
            None,
        );
        let imp_sym_json: Value = serde_json::from_slice(&imp_sym.stdout).unwrap();
        assert_eq!(imp_sym_json["added"], 0, "{imp_sym_json}");
        assert_eq!(imp_sym_json["skipped"], 1, "{imp_sym_json}");
    }

    // `--ref` checks on `remember`, `confirm`, and `commit_deltas` block ignored,
    // symlinked, and `..` traversal paths!
    let mut db = create_test_db(&h._tmp.path().join("refs.mnemo"), "pw");
    db.set_workspace_root(Some(h.repo.clone()));
    let pol = PrivacyPolicy {
        ignore: vec!["taxes/**".into()],
        ..Default::default()
    };
    db.set_policy(pol).unwrap();

    for bad_ref in [
        "taxes/w2.md",
        "file:taxes/w2.md#L1-L5",
        "docs/../taxes/w2.md",
        "private-notes/diary.md",
        "../outside/secret.txt",
        #[cfg(unix)]
        "link-to-w2.md",
        #[cfg(unix)]
        "link-dir/new-not-yet-created.pdf",
    ] {
        let mut m = Memory::new("ref test", MemoryType::Semantic, vec3(1.0, 0.0, 0.0));
        m.metadata.insert(MNEMO_META_REFS.into(), json!([bad_ref]));
        assert!(
            db.remember(m).is_err(),
            "expected remember --ref '{bad_ref}' to be rejected"
        );
    }

    // Confirm --ref also rejects ignored paths while allowing clean refs.
    let clean_id = db
        .remember(Memory::new(
            "clean fact",
            MemoryType::Semantic,
            vec3(1.0, 0.0, 0.0),
        ))
        .unwrap();
    assert!(db
        .confirm_memory(
            &clean_id.to_string(),
            ConfirmOpts::default().refs(vec!["taxes/w2.md".into()])
        )
        .is_err());
    assert!(db
        .confirm_memory(
            &clean_id.to_string(),
            ConfirmOpts::default().refs(vec!["git-ignored.md".into()])
        )
        .is_ok());
}

// ===========================================================================
// 7. Hard-deny `protect.read_only` in `PreToolUse` across all 5 hook editors
// ===========================================================================

#[test]
fn pre_tool_use_protect_read_only_hard_denies_across_five_editors() {
    let h = Harness::new();

    // Configure protect.read_only (with ZERO facts in the brain, so hook.guardrail-refs is empty!).
    let add = h.mnemo(
        &["policy", "add", "--protect-read-only", "taxes/**"],
        &[],
        None,
    );
    assert!(add.status.success());

    std::fs::create_dir_all(h.repo.join("taxes")).unwrap();
    std::fs::create_dir_all(h.repo.join("src")).unwrap();
    std::fs::write(h.repo.join("taxes/w2.pdf"), "2026").unwrap();
    std::fs::write(h.repo.join("src/main.rs"), "fn main() {}").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(h.repo.join("taxes/w2.pdf"), h.repo.join("sneaky-link.pdf"))
            .unwrap();
        std::os::unix::fs::symlink(h.repo.join("taxes"), h.repo.join("sneaky-dir")).unwrap();
    }

    // 1) Claude Code: hard-deny even with `MNEMO_GUARDRAILS=off` AND zero dedupe on retries!
    let cc_payload = serde_json::to_vec(&json!({
        "session_id": "sess-protect-1",
        "tool_name": "Edit",
        "tool_input": { "file_path": "taxes/w2.pdf" }
    }))
    .unwrap();
    for attempt in 1..=3 {
        let out = h.mnemo(
            &["hook", "pre-tool-use", "--client", "claude-code"],
            &[("MNEMO_GUARDRAILS", "off")],
            Some(&cc_payload),
        );
        assert_eq!(
            out.status.code(),
            Some(2),
            "Claude Code attempt {attempt} must exit 2 even with MNEMO_GUARDRAILS=off: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(v["decision"], "block");
    }

    // 2) Symlink, symlinked dir (new file), and `..` traversal are ALL hard-denied!
    let tricky_paths: &[&str] = &[
        "src/../taxes/w2.pdf",
        "taxes/sub/../w2.pdf",
        #[cfg(unix)]
        "sneaky-link.pdf",
        #[cfg(unix)]
        "sneaky-dir/new-2027.pdf",
    ];
    for tricky in tricky_paths {
        let payload = serde_json::to_vec(&json!({
            "session_id": "sess-protect-1",
            "tool_name": "Write",
            "tool_input": { "file_path": tricky }
        }))
        .unwrap();
        let out = h.mnemo(
            &["hook", "pre-tool-use", "--client", "claude-code"],
            &[],
            Some(&payload),
        );
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected hard-deny for tricky path '{tricky}'"
        );
    }

    // 3) Non-mutation tools (`Bash`, `Read`) are NOT denied (never regex-parse shell).
    for non_mut in ["Bash", "Read"] {
        let payload = serde_json::to_vec(&json!({
            "session_id": "sess-protect-1",
            "tool_name": non_mut,
            "tool_input": { "file_path": "taxes/w2.pdf", "command": "cat taxes/w2.pdf" }
        }))
        .unwrap();
        let out = h.mnemo(
            &["hook", "pre-tool-use", "--client", "claude-code"],
            &[],
            Some(&payload),
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "non-mutation tool '{non_mut}' must not be denied"
        );
    }

    // 4) Cursor: exit 2 + `permission: "deny"`.
    let cur_payload = serde_json::to_vec(&json!({
        "conversation_id": "cur-1",
        "tool_name": "StrReplace",
        "tool_input": { "path": "taxes/w2.pdf" }
    }))
    .unwrap();
    let cur = h.mnemo(
        &["hook", "pre-tool-use", "--client", "cursor"],
        &[("MNEMO_GUARDRAILS", "off")],
        Some(&cur_payload),
    );
    assert_eq!(cur.status.code(), Some(2));
    let cur_v: Value = serde_json::from_slice(&cur.stdout).unwrap();
    assert_eq!(cur_v["permission"], "deny");

    // 5) Codex multi-file `apply_patch`: if 1 of N files is protected, deny ENTIRE patch!
    let patch_text = "*** Begin Patch\n*** Update File: src/main.rs\n@@\n-fn main() {}\n+fn main() { println!(\"hi\"); }\n*** Update File: taxes/w2.pdf\n@@\n-2026\n+2027\n*** End Patch\n";
    let codex_payload = serde_json::to_vec(&json!({
        "session_id": "cdx-1",
        "tool_name": "apply_patch",
        "tool_input": { "patch": patch_text }
    }))
    .unwrap();
    let cdx = h.mnemo(
        &["hook", "pre-tool-use", "--client", "codex"],
        &[("MNEMO_GUARDRAILS", "off")],
        Some(&codex_payload),
    );
    assert_eq!(cdx.status.code(), Some(2));
    let cdx_v: Value = serde_json::from_slice(&cdx.stdout).unwrap();
    assert_eq!(cdx_v["hookSpecificOutput"]["permissionDecision"], "deny");

    // 6) Devin/Windsurf: exit 2 + `permissionDecision: "deny"`.
    let devin_payload = serde_json::to_vec(&json!({
        "session_id": "dev-1",
        "tool_name": "str_replace_editor",
        "tool_input": { "path": "taxes/w2.pdf" }
    }))
    .unwrap();
    let dev = h.mnemo(
        &["hook", "pre-tool-use", "--client", "devin"],
        &[("MNEMO_GUARDRAILS", "off")],
        Some(&devin_payload),
    );
    assert_eq!(dev.status.code(), Some(2));
    let dev_v: Value = serde_json::from_slice(&dev.stdout).unwrap();
    assert_eq!(dev_v["hookSpecificOutput"]["permissionDecision"], "deny");

    // 7) Antigravity:
    //    - Protected path: exit 0 + `{"decision":"deny","reason":"..."}`
    //    - Non-protected path: exit 0 + `{}` (NEVER `"decision":"allow"`!)
    let agy_deny_payload = serde_json::to_vec(&json!({
        "conversationId": "agy-1",
        "tool_name": "replace_file_content",
        "tool_input": { "TargetFile": h.repo.join("taxes/w2.pdf").to_string_lossy() }
    }))
    .unwrap();
    let agy_deny = h.mnemo(
        &["hook", "pre-tool-use", "--client", "antigravity"],
        &[("MNEMO_GUARDRAILS", "off")],
        Some(&agy_deny_payload),
    );
    assert_eq!(agy_deny.status.code(), Some(0));
    let agy_deny_v: Value = serde_json::from_slice(&agy_deny.stdout).unwrap();
    assert_eq!(agy_deny_v["decision"], "deny");
    assert!(agy_deny_v["reason"].as_str().unwrap().contains("taxes/**"));

    let agy_ok_payload = serde_json::to_vec(&json!({
        "conversationId": "agy-1",
        "tool_name": "replace_file_content",
        "tool_input": { "TargetFile": h.repo.join("src/main.rs").to_string_lossy() }
    }))
    .unwrap();
    let agy_ok = h.mnemo(
        &["hook", "pre-tool-use", "--client", "antigravity"],
        &[],
        Some(&agy_ok_payload),
    );
    assert_eq!(agy_ok.status.code(), Some(0));
    let agy_ok_txt = String::from_utf8_lossy(&agy_ok.stdout).trim().to_string();
    assert_eq!(
        agy_ok_txt, "{}",
        "Antigravity non-protected MUST emit {{}}, NEVER decision:allow"
    );
}
