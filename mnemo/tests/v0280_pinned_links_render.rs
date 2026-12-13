//! v0.28.0 PR 3 (`v0280-3`, `spec.v0280` rev 2, `REV-034.3`, `REV-034.4`, `REV-036.3`):
//! End-to-end integration tests for:
//! 1. Zero-omission pinned invariants (`--pin`/`--no-pin`/`--pin-scope`, `unpin`,
//!    `mnemo pinned`, MCP `pinned`, `boot` reserved 50% band + loud `[PINNED OVERFLOW]`
//!    banner, and `doctor` `"pinned"` bloat thresholds).
//! 2. Canonical external file links (`mnemo link <path> --role canonical|list|remove`,
//!    MCP `links`, `.mnemoignore`/`policy.ignore`/`..`/symlink refusal, stat-only `<1ms`
//!    `boot`, 64 KiB stream-hash `stale`/`doctor` with `50 MiB` cap, recall/export exclusion).
//! 3. Template-free `mnemo render` (`--prefix` / `--pinned --scope`, `--columns`,
//!    `--format markdown|csv`, deterministic sort, `VisibilitySet::DEFAULT`,
//!    `sanitize_for_share`, OWASP CSV formula-injection neutralization, Markdown escaping,
//!    and atomic `--out` write with ignore/protect_read_only/symlink/`..` refusal).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use mnemo_engine::{
    render::{csv_escape_cell, markdown_escape_cell},
    CanonicalLinkStatState, CanonicalLinkVerifyState, DoctorOptions, DoctorStatus, Memory,
    MemoryType, Mnemo, MnemoConfig, MnemoError, PrivacyPolicy, RecallRequest, VisibilitySet,
    MNEMO_META_PINNED, MNEMO_META_PIN_SCOPE, MNEMO_META_VISIBILITY,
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
            &["onboard", "--yes", "--no-model", "--client", "claude-code"],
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

    fn mcp_calls(&self, calls: &[Value]) -> Vec<Value> {
        let mut payload = String::new();
        payload.push_str(
            r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        );
        payload.push('\n');
        payload.push_str(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        payload.push('\n');
        for (idx, call) in calls.iter().enumerate() {
            let req = json!({
                "jsonrpc": "2.0",
                "id": idx + 1,
                "method": "tools/call",
                "params": call,
            });
            payload.push_str(&req.to_string());
            payload.push('\n');
        }
        let out = self.mnemo(
            &["serve", "--mcp", "--shared"],
            &[],
            Some(payload.as_bytes()),
        );
        assert!(
            out.status.success(),
            "mcp serve failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut responses = Vec::new();
        for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
            let v: Value = serde_json::from_str(line).unwrap();
            if v.get("id")
                .and_then(Value::as_u64)
                .is_some_and(|id| id >= 1)
            {
                responses.push(v);
            }
        }
        responses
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

fn pin_mem(content: &str, scope: Option<&str>, vis: Option<&str>) -> Memory {
    let mut m = Memory::new(
        content.to_string(),
        MemoryType::Procedural,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    m.metadata
        .insert(MNEMO_META_PINNED.into(), Value::Bool(true));
    if let Some(s) = scope {
        m.metadata
            .insert(MNEMO_META_PIN_SCOPE.into(), Value::String(s.into()));
    }
    if let Some(v) = vis {
        m.metadata
            .insert(MNEMO_META_VISIBILITY.into(), Value::String(v.into()));
    }
    m
}

// =========================================================================
// 1. Zero-Omission Pinned Invariants (Engine + CLI + MCP + Boot + Doctor)
// =========================================================================

#[test]
fn pinned_invariants_engine_overflow_doctor_and_cli_mcp() {
    // --- Engine: deterministic ordering, visibility, loud PinnedOverflow, doctor bloat ---
    let (_dir, _path, mut db) = temp_db();
    db.remember_keyed(
        pin_mem("Never force-push main.", Some("git"), None),
        "rule.git-force",
    )
    .unwrap();
    db.remember_keyed(
        pin_mem("Always run fmt + clippy before PR.", Some("ci"), None),
        "rule.ci-checks",
    )
    .unwrap();
    db.remember_keyed(
        pin_mem("Private pinned secret rule.", Some("git"), Some("private")),
        "rule.private-pin",
    )
    .unwrap();
    db.flush().unwrap();

    // Default visibility excludes private pinned items; sorted by (pin_scope, key, id).
    let rep = db
        .pinned_memories(None, None, false, VisibilitySet::DEFAULT)
        .unwrap();
    let keys: Vec<Option<&str>> = rep.items.iter().map(|i| i.key.as_deref()).collect();
    assert_eq!(keys, vec![Some("rule.ci-checks"), Some("rule.git-force")]);
    assert!(rep.rendered.contains("Never force-push main."));
    assert!(!rep.rendered.contains("Private pinned secret rule."));

    // Loud overflow error on tiny budget (NEVER silently truncates).
    let err = db
        .pinned_memories(None, Some(20), false, VisibilitySet::DEFAULT)
        .unwrap_err();
    match err {
        MnemoError::PinnedOverflow {
            needed_bytes,
            budget_bytes,
            count,
            ..
        } => {
            assert_eq!(budget_bytes, 20);
            assert_eq!(count, 2);
            assert!(needed_bytes > 20);
        }
        other => panic!("expected PinnedOverflow, got {other:?}"),
    }

    // `unlimited = true` returns every item verbatim regardless of budget.
    let unlim = db
        .pinned_memories(None, Some(20), true, VisibilitySet::DEFAULT)
        .unwrap();
    assert_eq!(unlim.items.len(), 2);

    // Doctor bloat thresholds: <=4 KiB Ok, >4 KiB Warn, >8 KiB Issue.
    let doc_ok = db.doctor(&DoctorOptions::default()).unwrap();
    let pin_check_ok = doc_ok.checks.iter().find(|c| c.id == "pinned").unwrap();
    assert_eq!(pin_check_ok.status, DoctorStatus::Ok);

    let big_4500 = "x".repeat(4_500);
    db.remember_keyed(pin_mem(&big_4500, Some("bloat"), None), "rule.bloat1")
        .unwrap();
    let doc_warn = db.doctor(&DoctorOptions::default()).unwrap();
    let pin_check_warn = doc_warn.checks.iter().find(|c| c.id == "pinned").unwrap();
    assert_eq!(pin_check_warn.status, DoctorStatus::Warn);
    assert!(pin_check_warn.summary.contains("bloat="));

    let big_5000 = "y".repeat(5_000);
    db.remember_keyed(pin_mem(&big_5000, Some("bloat"), None), "rule.bloat2")
        .unwrap();
    let doc_issue = db.doctor(&DoctorOptions::default()).unwrap();
    let pin_check_issue = doc_issue.checks.iter().find(|c| c.id == "pinned").unwrap();
    assert_eq!(pin_check_issue.status, DoctorStatus::Issue);
    assert!(pin_check_issue.summary.contains("bloat="));

    // --- CLI + Boot + MCP ---
    let h = Harness::new();
    let mut vec384 = vec![0.0f32; 384];
    vec384[0] = 1.0;
    let batch_json = json!({
        "facts": [
            {
                "key": "rule.format-v9",
                "content": "Keep format at v9 until a major bump.",
                "memory_type": "procedural",
                "vector": vec384,
                "pinned": true,
                "pin_scope": "engine"
            },
            {
                "key": "rule.ci-green",
                "content": "Always verify CI green before squash merge.",
                "memory_type": "procedural",
                "vector": vec384,
                "pinned": false
            },
            {
                "key": "rule.secret-priv",
                "content": "Super private pinned note",
                "memory_type": "semantic",
                "visibility": "private",
                "vector": vec384,
                "pinned": true,
                "pin_scope": "engine"
            }
        ]
    });
    let batch_path = h.repo.join("pin_batch.json");
    std::fs::write(&batch_path, serde_json::to_string(&batch_json).unwrap()).unwrap();
    let c_out = h.mnemo(
        &["commit", "--from-json", batch_path.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        c_out.status.success(),
        "commit pin_batch failed: {}",
        String::from_utf8_lossy(&c_out.stderr)
    );

    // Exercise `mnemo update --pin --pin-scope release` on `rule.ci-green`.
    let g_ci = h.mnemo(
        &["get", "--key", "rule.ci-green", "--format", "json"],
        &[],
        None,
    );
    assert!(g_ci.status.success());
    let ci_id = serde_json::from_slice::<Value>(&g_ci.stdout).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let u_pin = h.mnemo(
        &["update", &ci_id, "--pin", "--pin-scope", "release"],
        &[],
        None,
    );
    assert!(
        u_pin.status.success(),
        "update --pin failed: {}",
        String::from_utf8_lossy(&u_pin.stderr)
    );

    // `mnemo pinned --format json`
    let p_json = h.mnemo(&["pinned", "--format", "json"], &[], None);
    assert!(p_json.status.success());
    let pv: Value = serde_json::from_slice(&p_json.stdout).unwrap();
    let items = pv["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["key"], "rule.format-v9");
    assert_eq!(items[1]["key"], "rule.ci-green");

    // `mnemo pinned --budget 20` fails loudly (non-zero exit, zero truncation).
    let p_ov = h.mnemo(&["pinned", "--budget", "20"], &[], None);
    assert!(!p_ov.status.success());
    let ov_err = String::from_utf8_lossy(&p_ov.stderr);
    assert!(ov_err.contains("pinned invariants overflow"), "{ov_err}");

    // `mnemo pinned --budget 20 --unlimited` succeeds verbatim.
    let p_unlim = h.mnemo(&["pinned", "--budget", "20", "--unlimited"], &[], None);
    assert!(p_unlim.status.success());
    let unlim_out = String::from_utf8_lossy(&p_unlim.stdout);
    assert!(unlim_out.contains("Keep format at v9"));
    assert!(unlim_out.contains("Always verify CI green"));

    // `mnemo boot` emits verbatim `## Pinned Invariants` when within budget.
    let boot_ok = h.mnemo(
        &["boot", "--as", "worker-test", "--budget", "8000"],
        &[],
        None,
    );
    assert!(boot_ok.status.success());
    let boot_text = String::from_utf8_lossy(&boot_ok.stdout);
    assert!(boot_text.contains("## Pinned Invariants"), "{boot_text}");
    assert!(boot_text.contains("Keep format at v9"), "{boot_text}");
    assert!(!boot_text.contains("Super private pinned note"));

    // Add a ~600 B pinned rule so total pinned > 50% of a 1000 B boot budget,
    // triggering the complete `[PINNED OVERFLOW]` banner with per-scope commands without crashing!
    let big_batch = json!({
        "facts": [{
            "key": "rule.long-checklist",
            "content": format!("Checklist invariant: {}", "verify-step ".repeat(55)),
            "memory_type": "procedural",
            "vector": vec384,
            "pinned": true,
            "pin_scope": "engine"
        }]
    });
    let big_batch_path = h.repo.join("pin_big.json");
    std::fs::write(&big_batch_path, serde_json::to_string(&big_batch).unwrap()).unwrap();
    assert!(h
        .mnemo(
            &["commit", "--from-json", big_batch_path.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());

    let boot_ov = h.mnemo(
        &["boot", "--as", "worker-test", "--budget", "1000"],
        &[],
        None,
    );
    assert!(
        boot_ov.status.success(),
        "boot must not crash on pinned overflow: {}",
        String::from_utf8_lossy(&boot_ov.stderr)
    );
    let boot_ov_text = String::from_utf8_lossy(&boot_ov.stdout);
    assert!(
        boot_ov_text.contains("[PINNED OVERFLOW]"),
        "expected loud [PINNED OVERFLOW] banner:\n{boot_ov_text}"
    );
    assert!(
        boot_ov_text.contains("mnemo pinned --scope engine"),
        "expected per-scope command in boot overflow banner:\n{boot_ov_text}"
    );

    // Unpin the temporary long rule before the remaining MCP & unpin checks.
    assert!(h
        .mnemo(&["unpin", "rule.long-checklist"], &[], None)
        .status
        .success());

    // MCP `pinned` tool: default succeeds verbatim, tiny budget_bytes returns MCP error, `unlimited` succeeds.
    let mcp_res = h.mcp_calls(&[
        json!({"name": "pinned", "arguments": {}}),
        json!({"name": "pinned", "arguments": {"budget_bytes": 20}}),
        json!({"name": "pinned", "arguments": {"budget_bytes": 20, "unlimited": true}}),
    ]);
    assert_eq!(mcp_res.len(), 3);
    assert!(mcp_res[0]["result"]["isError"].as_bool() != Some(true));
    let mcp_text = mcp_res[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_text.contains("Keep format at v9"));
    assert!(!mcp_text.contains("Super private pinned note"));
    // Tiny budget -> error!
    assert!(
        mcp_res[1].get("error").is_some()
            || mcp_res[1]["result"]["isError"].as_bool() == Some(true),
        "expected MCP pinned overflow error: {}",
        mcp_res[1]
    );
    // Unlimited -> ok!
    assert!(mcp_res[2]["result"]["isError"].as_bool() != Some(true));

    // `mnemo unpin` removes pinned status cleanly.
    let unpin = h.mnemo(&["unpin", "rule.ci-green"], &[], None);
    assert!(
        unpin.status.success(),
        "unpin failed: {}",
        String::from_utf8_lossy(&unpin.stderr)
    );
    let p_after = h.mnemo(&["pinned", "--format", "json"], &[], None);
    let pv_after: Value = serde_json::from_slice(&p_after.stdout).unwrap();
    assert_eq!(pv_after["items"].as_array().unwrap().len(), 1);
    assert_eq!(pv_after["items"][0]["key"], "rule.format-v9");
}

// =========================================================================
// 2. Canonical External File Links (Stat-only Boot, 64 KiB Hash, 50 MiB Cap)
// =========================================================================

#[test]
fn canonical_external_links_stat_hash_cap_ignore_and_mcp() {
    let (_dir, _path, mut db) = temp_db();
    let root = db.workspace_root().unwrap().to_path_buf();

    // Create a normal canonical file, an ignored file, and a >50 MiB sparse file.
    let ledger = root.join("docs").join("ledger.csv");
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    std::fs::write(&ledger, "date,amount\n2026-01-01,100\n").unwrap();

    let ignored = root.join("secrets").join("keys.txt");
    std::fs::create_dir_all(ignored.parent().unwrap()).unwrap();
    std::fs::write(&ignored, "not allowed").unwrap();
    std::fs::write(root.join(".mnemoignore"), "secrets/**\n").unwrap();

    let pol = PrivacyPolicy {
        ignore: vec!["taxes/**".into()],
        ..Default::default()
    };
    db.set_policy(pol).unwrap();
    let tax_file = root.join("taxes").join("2026.csv");
    std::fs::create_dir_all(tax_file.parent().unwrap()).unwrap();
    std::fs::write(&tax_file, "tax,data\n").unwrap();

    // Refuses .mnemoignore, inside-brain policy.ignore, and `..` escape.
    assert!(db
        .link_canonical("secrets/keys.txt", "canonical", None, None)
        .is_err());
    assert!(db
        .link_canonical("taxes/2026.csv", "canonical", None, None)
        .is_err());
    assert!(db
        .link_canonical("../outside.csv", "canonical", None, None)
        .is_err());

    #[cfg(unix)]
    {
        let outside = tempfile::NamedTempFile::new().unwrap();
        let sym = root.join("escape_link.csv");
        std::os::unix::fs::symlink(outside.path(), &sym).unwrap();
        assert!(
            db.link_canonical("escape_link.csv", "canonical", None, None)
                .is_err(),
            "symlink escaping repo root must be refused"
        );
    }

    // Link valid canonical file.
    let (_lid, rec) = db
        .link_canonical(
            "docs/ledger.csv",
            "canonical",
            Some("finance"),
            Some("Monthly operating ledger"),
        )
        .unwrap();
    assert_eq!(rec.path, "docs/ledger.csv");
    assert_eq!(rec.sha256.as_ref().unwrap().len(), 64);

    // Canonical links MUST NOT pollute normal recall!
    let hits = db
        .recall(&RecallRequest::new(vec![1.0, 0.0, 0.0, 0.0]).keywords("ledger"))
        .unwrap();
    assert!(
        hits.is_empty(),
        "canonical_link leaked into recall: {hits:?}"
    );

    // Stat-only check reports Ok.
    let stats = db.canonical_links_stat(None).unwrap();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].state, CanonicalLinkStatState::Ok);

    // Verify check reports Ok.
    let checks = db.canonical_links_verify().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].state, CanonicalLinkVerifyState::Ok);

    // Modify bytes -> stat reports ChangedStat AND verify stream-hashes and reports ChangedHash.
    std::fs::write(&ledger, "date,amount\n2026-01-01,250\n2026-02-01,300\n").unwrap();
    let stats_changed = db.canonical_links_stat(None).unwrap();
    assert_eq!(stats_changed[0].state, CanonicalLinkStatState::ChangedStat);
    let checks_changed = db.canonical_links_verify().unwrap();
    assert!(matches!(
        checks_changed[0].state,
        CanonicalLinkVerifyState::ChangedHash { .. }
    ));

    // `stale()` and `doctor()` surface canonical drift!
    let stale_items = db.stale().unwrap();
    assert!(
        stale_items
            .iter()
            .any(|s| s.what.contains("canonical") && s.text.contains("docs/ledger.csv")),
        "expected canonical drift in stale(): {stale_items:?}"
    );
    let doc = db.doctor(&DoctorOptions::default()).unwrap();
    let link_check = doc
        .checks
        .iter()
        .find(|c| c.id == "canonical_links")
        .unwrap();
    assert_eq!(link_check.status, DoctorStatus::Warn);

    // Large file > 50 MiB (sparse file via set_len -> instant, zero disk bloat):
    // link -> change size by 4096 bytes -> verify reports `StatChangedLarge` without hashing!
    let big_path = root.join("data").join("big.sqlite");
    std::fs::create_dir_all(big_path.parent().unwrap()).unwrap();
    {
        let f = std::fs::File::create(&big_path).unwrap();
        f.set_len(51 * 1024 * 1024).unwrap();
    }
    let (_big_id, big_rec) = db
        .link_canonical(
            "data/big.sqlite",
            "canonical",
            Some("db"),
            Some("Large WAL db"),
        )
        .unwrap();
    assert!(
        big_rec.sha256.is_none(),
        ">50 MiB file must not be hashed on link"
    );
    {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&big_path)
            .unwrap();
        f.set_len(51 * 1024 * 1024 + 4096).unwrap();
    }
    let checks_big = db.canonical_links_verify().unwrap();
    let big_check = checks_big
        .iter()
        .find(|c| c.link.path == "data/big.sqlite")
        .unwrap();
    assert!(matches!(
        big_check.state,
        CanonicalLinkVerifyState::StatChangedLarge { .. }
    ));

    // Delete ledger -> reports Missing.
    std::fs::remove_file(&ledger).unwrap();
    let stats_missing = db.canonical_links_stat(None).unwrap();
    let led_stat = stats_missing
        .iter()
        .find(|s| s.link.path == "docs/ledger.csv")
        .unwrap();
    assert_eq!(led_stat.state, CanonicalLinkStatState::Missing);

    // Unlink removes it cleanly.
    assert_eq!(db.unlink_canonical("docs/ledger.csv").unwrap(), 1);
    assert_eq!(db.canonical_links_stat(None).unwrap().len(), 1);

    // --- CLI + Boot + MCP + export --git exclusion ---
    let h = Harness::new();
    let cli_doc = h.repo.join("docs").join("spec.md");
    std::fs::create_dir_all(cli_doc.parent().unwrap()).unwrap();
    std::fs::write(&cli_doc, "# Spec v1\n").unwrap();

    let l_add = h.mnemo(
        &[
            "link",
            "docs/spec.md",
            "--role",
            "canonical",
            "--scope",
            "arch",
            "--note",
            "Architecture spec",
        ],
        &[],
        None,
    );
    assert!(
        l_add.status.success(),
        "mnemo link failed: {}",
        String::from_utf8_lossy(&l_add.stderr)
    );

    let l_list = h.mnemo(&["link", "list", "--format", "json"], &[], None);
    assert!(l_list.status.success());
    let lv: Value = serde_json::from_slice(&l_list.stdout).unwrap();
    let arr = lv.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["link"]["path"], "docs/spec.md");
    assert_eq!(arr[0]["state"], "ok");

    // `mnemo boot` shows `## Canonical Sources` with stat-only badge.
    let boot = h.mnemo(&["boot", "--as", "worker-test"], &[], None);
    assert!(boot.status.success());
    let bt = String::from_utf8_lossy(&boot.stdout);
    assert!(bt.contains("## Canonical Sources"), "{bt}");
    assert!(bt.contains("[canonical | ok] docs/spec.md"), "{bt}");

    // Modify file -> `boot` shows `[canonical | changed (stat)]`!
    std::fs::write(&cli_doc, "# Spec v2 with extra bytes\n").unwrap();
    let boot2 = h.mnemo(&["boot", "--as", "worker-test"], &[], None);
    let bt2 = String::from_utf8_lossy(&boot2.stdout);
    assert!(
        bt2.contains("[canonical | changed (stat)] docs/spec.md"),
        "{bt2}"
    );

    // MCP `links` tool returns read-only stat summary.
    let mcp = h.mcp_calls(&[json!({"name": "links", "arguments": {}})]);
    assert_eq!(mcp.len(), 1);
    assert!(mcp[0]["result"]["isError"].as_bool() != Some(true));
    let lt = mcp[0]["result"]["content"][0]["text"].as_str().unwrap();
    let ljson: Value = serde_json::from_str(lt).unwrap();
    assert_eq!(ljson[0]["link"]["path"], "docs/spec.md");
    assert_eq!(ljson[0]["state"], "changed_stat");

    // `export --git` MUST exclude `_mnemo.kind = "canonical_link"` records.
    let exp = h.mnemo(&["export", "--git"], &[], None);
    assert!(
        exp.status.success(),
        "export --git failed: {}",
        String::from_utf8_lossy(&exp.stderr)
    );
    let brain_md = String::from_utf8_lossy(&exp.stdout);
    assert!(
        !brain_md.contains("canonical_link"),
        "canonical_link leaked into export --git output"
    );

    let l_rm = h.mnemo(&["link", "remove", "docs/spec.md"], &[], None);
    assert!(l_rm.status.success());
    let l_after = h.mnemo(&["link", "list", "--format", "json"], &[], None);
    let lv_after: Value = serde_json::from_slice(&l_after.stdout).unwrap();
    assert_eq!(lv_after.as_array().unwrap().len(), 0);
}

// =========================================================================
// 3. Template-Free `mnemo render` (OWASP CSV, Markdown, Privacy, Atomic Out)
// =========================================================================

#[test]
fn render_owasp_csv_markdown_redaction_and_atomic_out_guards() {
    // Unit-level OWASP CSV formula neutralization (all 6 dangerous triggers, raw AND trimmed).
    let formula_cases: &[(&str, &str)] = &[
        ("=SUM(A1:A2)", "\"'=SUM(A1:A2)\""),
        ("+1+2", "\"'+1+2\""),
        ("-2+3", "\"'-2+3\""),
        ("@SUM(A1)", "\"'@SUM(A1)\""),
        ("\t=1+1", "\"'\t=1+1\""),
        ("\r=1+1", "\"'\r=1+1\""),
        (
            "   =HYPERLINK(\"http://evil\")",
            "\"'   =HYPERLINK(\"\"http://evil\"\")\"",
        ),
        ("  +cmd|' /C calc'!A0", "\"'  +cmd|' /C calc'!A0\""),
        ("plain safe cell", "plain safe cell"),
        ("cell, with \"quotes\"", "\"cell, with \"\"quotes\"\"\""),
    ];
    for &(raw, expected) in formula_cases {
        assert_eq!(
            csv_escape_cell(raw),
            expected,
            "OWASP CSV escape mismatch for {raw:?}"
        );
    }

    // Markdown table escaping.
    assert_eq!(
        markdown_escape_cell("a | b \\ c\nline2"),
        "a \\| b \\\\ c<br>line2"
    );

    // End-to-end CLI render tests.
    let h = Harness::new();

    // Set privacy policy with `ignore` and `protect_read_only` (note: secrets/pii stay off so we
    // can test that `render` STILL redacts secret shapes & home paths via `sanitize_for_share`
    // even on brains where secrets mode wasn't enabled at write time!).
    let pol_set = h.mnemo(
        &[
            "policy",
            "add",
            "--ignore",
            "ignored_dir/**",
            "--protect-read-only",
            "protected/**",
        ],
        &[],
        None,
    );
    assert!(
        pol_set.status.success(),
        "policy set failed: {}",
        String::from_utf8_lossy(&pol_set.stderr)
    );
    std::fs::write(h.repo.join(".mnemoignore"), "secret_out/**\n").unwrap();

    // Write facts via atomic `mnemo commit` (no embedder model needed): formula payload, secret/home-path payload, private record.
    let mut vec384 = vec![0.0f32; 384];
    vec384[0] = 1.0;
    let fake_tok = format!("{}{}", "sk_live_", "1234567890abcdef12345678");
    let render_batch = json!({
        "facts": [
            {
                "key": "decision.a-formula",
                "content": "  =HYPERLINK(\"https://x.test\") | pipe\nline2",
                "memory_type": "semantic",
                "refs": ["docs/spec.md"],
                "pinned": true,
                "pin_scope": "sec",
                "vector": vec384
            },
            {
                "key": "decision.b-redact",
                "content": format!("Leak {fake_tok} and /Users/alice/dev/secret.txt"),
                "memory_type": "semantic",
                "pinned": true,
                "pin_scope": "sec",
                "vector": vec384
            },
            {
                "key": "decision.c-private",
                "content": "Top secret private decision",
                "memory_type": "semantic",
                "visibility": "private",
                "pinned": true,
                "pin_scope": "sec",
                "vector": vec384
            }
        ]
    });
    let rb_path = h.repo.join("render_batch.json");
    std::fs::write(&rb_path, serde_json::to_string(&render_batch).unwrap()).unwrap();
    let rc = h.mnemo(
        &["commit", "--from-json", rb_path.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        rc.status.success(),
        "commit render_batch failed: {}",
        String::from_utf8_lossy(&rc.stderr)
    );

    // 1. Markdown render by --prefix: excludes private, redacts secrets & home paths, escapes pipes/newlines.
    let md_out = h.mnemo(
        &[
            "render",
            "--prefix",
            "decision.",
            "--columns",
            "key,epistemic,content,refs",
            "--format",
            "markdown",
        ],
        &[],
        None,
    );
    assert!(
        md_out.status.success(),
        "render markdown failed: {}",
        String::from_utf8_lossy(&md_out.stderr)
    );
    let md = String::from_utf8_lossy(&md_out.stdout);
    assert!(md.contains("| key | epistemic | content | refs |"), "{md}");
    assert!(md.contains("decision.a-formula"), "{md}");
    assert!(md.contains("\\| pipe<br>line2"), "{md}");
    assert!(md.contains("decision.b-redact"), "{md}");
    assert!(!md.contains(&fake_tok), "{md}");
    assert!(!md.contains("/Users/alice/"), "{md}");
    assert!(!md.contains("Top secret private decision"), "{md}");

    // 2. CSV render by --pinned --scope sec + atomic --out write.
    let csv_path = h.repo.join("out").join("sec_rules.csv");
    std::fs::create_dir_all(csv_path.parent().unwrap()).unwrap();
    let csv_out = h.mnemo(
        &[
            "render",
            "--pinned",
            "--scope",
            "sec",
            "--columns",
            "key,content",
            "--format",
            "csv",
            "--out",
            "out/sec_rules.csv",
        ],
        &[],
        None,
    );
    assert!(
        csv_out.status.success(),
        "render csv --out failed: {}",
        String::from_utf8_lossy(&csv_out.stderr)
    );
    let csv = std::fs::read_to_string(&csv_path).unwrap();
    assert!(csv.starts_with("key,content\n"), "{csv}");
    assert!(
        csv.contains("\"'  =HYPERLINK(\"\"https://x.test\"\") | pipe\nline2\""),
        "expected OWASP formula neutralization in CSV:\n{csv}"
    );
    assert!(!csv.contains(&fake_tok), "{csv}");
    assert!(!csv.contains("/Users/alice/"), "{csv}");
    assert!(!csv.contains("Top secret private decision"), "{csv}");

    // 3. Atomic `--out` MUST refuse `.mnemoignore`, `policy.ignore`, `policy.protect_read_only`, and `..` escape.
    let refused_paths: &[&str] = &[
        "secret_out/leak.csv",
        "ignored_dir/leak.csv",
        "protected/ledger.csv",
        "../outside.csv",
    ];
    for &bad in refused_paths {
        let res = h.mnemo(
            &["render", "--pinned", "--format", "csv", "--out", bad],
            &[],
            None,
        );
        assert!(
            !res.status.success(),
            "expected render --out {bad} to be refused"
        );
    }

    #[cfg(unix)]
    {
        let outside = tempfile::NamedTempFile::new().unwrap();
        let sym = h.repo.join("symlink_out.csv");
        std::os::unix::fs::symlink(outside.path(), &sym).unwrap();
        let res = h.mnemo(
            &[
                "render",
                "--pinned",
                "--format",
                "csv",
                "--out",
                "symlink_out.csv",
            ],
            &[],
            None,
        );
        assert!(
            !res.status.success(),
            "expected render --out symlink to be refused"
        );
        // Also verify symlink parent directory escape is refused.
        let outside_dir = tempfile::tempdir().unwrap();
        let sym_dir = h.repo.join("sym_dir");
        std::os::unix::fs::symlink(outside_dir.path(), &sym_dir).unwrap();
        let res2 = h.mnemo(
            &[
                "render",
                "--pinned",
                "--format",
                "csv",
                "--out",
                "sym_dir/escape.csv",
            ],
            &[],
            None,
        );
        assert!(
            !res2.status.success(),
            "expected render --out through symlinked directory to be refused"
        );
        assert!(
            !std::path::Path::new(&outside_dir.path().join("escape.csv")).exists(),
            "symlinked parent escape must not create target file"
        );
    }
}
