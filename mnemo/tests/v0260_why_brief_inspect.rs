//! v0.26.0 PR 2 (`v0260-2`, `spec.v0260` rev 2) integration tests:
//! 1. `mnemo why` (CLI + MCP + read-only BrainSet):
//!    - Exact `--ref` lineage walk (active `[Fact]`, keyed `[Superseded]` chain
//!      with dates, `--link` edges, related tasks, related findings, open
//!      project essence questions)
//!    - Local file SHA-256 match
//!    - `--as-of YYYY-MM-DD` and `--between D1..D2` date windowing
//!    - Strict `[Unknown]` gate (`REV-031.4`: never padded with `< 0.55`
//!      neighbors; `[Unknown · no confirmed Fact yet]` when only unconfirmed /
//!      hypotheses exist)
//!    - Strict privacy (`Visibility::Private` and unverified `SECURITY`
//!      findings excluded)
//!    - Read-only federated `BrainSet` query (`--attach personal:<path>:ro`)
//! 2. `mnemo brief` (CLI + MCP):
//!    - `--since YYYY-MM-DD` and `--since <git-ref>` (with git-touched file
//!      `[Unknown]` gap detection)
//!    - `--ref <PREFIX>` filter and `--pr` `Mnemo-Ref:` trailers (zero shadow
//!      git branches or committed raw transcripts)
//!    - Strict privacy & redaction: excludes `Visibility::Private`, unverified
//!      `SECURITY` findings, and raw prompt turns; redacts secrets (`ghp_...`,
//!      `sk-...`) and literal local home paths (`/Users/<name>/...`)
//! 3. `mnemo inspect` epistemic UI + 5-layer CSRF `POST /api/confirm` (`REV-031.1`):
//!    - Epistemic badges/counts in `/api/overview`, `/api/memories`, `/api/history`,
//!      and `?epistemic=needs_confirm` filter
//!    - Happy-path 1-click confirm for BOTH `[Unconfirmed]` and `[Hypothesis]`
//!      (`confirmed_via = "inspect"`, `confirmed_by = "inspect"`, persisted)
//!    - `--read-only` CLI flag and `MNEMO_INSPECT_READ_ONLY=1` refusal (403)
//!    - ALL 5 CSRF defense layers: wrong `Host`, wrong `Content-Type` (+ zero
//!      CORS), missing/mismatched `Origin` or `Sec-Fetch-Site != same-origin`,
//!      `?t=` query token on POST / wrong `X-Mnemo-Token`, and `>4 KiB` body or
//!      extra unknown JSON fields
//!    - 409 refusal on tombstoned/deleted, superseded, and system-kind ULIDs
//!      (task, essence, turn).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use mnemo_engine::{
    classify_memory, guide, parse_date_ymd, ConfirmOpts, EssenceScope, EssenceSection, FindingSpec,
    KdfParams, Memory, MemoryType, Mnemo, MnemoConfig, TaskSpec, ThreadTurn,
    MNEMO_META_CONFIRMED_BY, MNEMO_META_CONFIRMED_VIA, MNEMO_META_EPISTEMIC, MNEMO_META_LINKS,
    MNEMO_META_REFS, MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};

const PW: &str = "v0260-pr2-why-brief-inspect-pw";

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
        .env_remove("MNEMO_INSPECT_READ_ONLY")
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

fn mcp_rpc_calls(cwd: &Path, brain: &Path, extra_args: &[&str], reqs: &[Value]) -> Vec<Value> {
    let mut input = String::new();
    for r in reqs {
        input.push_str(&r.to_string());
        input.push('\n');
    }
    let mut cmd = Command::new(mnemo_bin());
    cmd.current_dir(cwd)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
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
// 1. `mnemo why`: lineage walk, strict [Unknown], windowing, privacy, BrainSet
// ---------------------------------------------------------------------------

#[test]
fn why_lineage_strict_unknown_windowing_privacy_and_federated_attach() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    run_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/auth.rs"), "pub fn verify_jwt() {}\n").unwrap();
    std::fs::write(repo.join("src/cache.rs"), "pub struct Cache;\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "initial"]);

    let brain = dir.path().join("project.mnemo");
    let attached_brain = dir.path().join("personal.mnemo");

    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.set_author(Some("planner-a".into()));

    // (a) Keyed lineage on `decision.auth` anchored to `file:src/auth.rs`:
    //     v1 (superseded) -> v2 (confirmed [Fact | file:src/auth.rs])
    let mut auth_v1 = Memory::new(
        "Use HS256 symmetric JWT tokens for internal auth",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    auth_v1.created_at = parse_date_ymd("2026-01-10").unwrap() + 3600;
    auth_v1
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    let (v1_id, _) = db.remember_keyed(auth_v1, "decision.auth").unwrap();

    // Linked companion fact via `_mnemo.links`
    let mut linked = Memory::new(
        "Rotate Ed25519 JWKS keys every 30 days",
        MemoryType::Semantic,
        vec![0.9, 0.1, 0.0, 0.0],
    );
    linked.created_at = parse_date_ymd("2026-03-15").unwrap() + 3600;
    let linked_id = db.remember(linked).unwrap();
    db.confirm_memory(&linked_id.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    let mut auth_v2 = Memory::new(
        "Switched from HS256 to EdDSA Ed25519 JWTs so services verify offline",
        MemoryType::Semantic,
        vec![0.95, 0.05, 0.0, 0.0],
    );
    auth_v2.created_at = parse_date_ymd("2026-03-15").unwrap() + 7200;
    auth_v2
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    auth_v2
        .metadata
        .insert(MNEMO_META_LINKS.into(), json!([linked_id.to_string()]));
    let (v2_id, _) = db.remember_keyed(auth_v2, "decision.auth").unwrap();
    db.confirm_memory("decision.auth", ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    // (b) Private fact anchored to `file:src/auth.rs` -> MUST NEVER LEAK!
    let mut priv_rec = Memory::new(
        "SECRET_PRIVATE_AUTH_NOTE_DO_NOT_LEAK",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    priv_rec
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    priv_rec
        .metadata
        .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
    let priv_id = db.remember(priv_rec).unwrap();
    db.confirm_memory(&priv_id.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    // (c) Related task + normal finding + unverified SECURITY finding (MUST NEVER LEAK!)
    let mut tspec = TaskSpec::new("Audit Ed25519 verifier");
    tspec.role = Some("worker".into());
    tspec.refs = vec!["file:src/auth.rs".into()];
    db.task_add(&tspec).unwrap();

    let mut f_ok = FindingSpec::new("RB-050.1", "CORRECTNESS", "MEDIUM", "Check clock skew");
    f_ok.refs = vec!["file:src/auth.rs".into()];
    db.finding_add(&f_ok).unwrap();

    let mut f_sec = FindingSpec::new(
        "RB-050.2",
        "SECURITY",
        "HIGH",
        "UNVERIFIED_ZERO_DAY_AUTH_BYPASS_SECRET",
    );
    f_sec.refs = vec!["file:src/auth.rs".into()];
    db.finding_add(&f_sec).unwrap();

    // (d) Open project essence question anchored to `file:src/auth.rs`
    db.essence_add(
        EssenceScope::Project,
        EssenceSection::Open,
        "Should we support multi-tenant JWKS caches?",
        Some(vec!["file:src/auth.rs".into()]),
    )
    .unwrap();

    // (e) Unconfirmed-only target `file:src/cache.rs` -> [Unknown · no confirmed Fact yet]
    let mut unconf = Memory::new(
        "Maybe use LRU cache for session lookups",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    unconf
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/cache.rs"]));
    unconf
        .metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
    db.remember(unconf).unwrap();

    db.flush().unwrap();
    db.close().unwrap();

    // Attached read-only personal brain with a confirmed fact for `file:src/auth.rs`
    let mut pdb = Mnemo::create(&attached_brain, PW, fast_cfg(4)).unwrap();
    let mut p_rec = Memory::new(
        "Personal note: always pin Ed25519 library versions in Cargo.lock",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    p_rec
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    let p_id = pdb.remember(p_rec).unwrap();
    pdb.confirm_memory(&p_id.to_string(), ConfirmOpts::via("cli").by("alice"))
        .unwrap();
    pdb.flush().unwrap();
    pdb.close().unwrap();

    let primary_bytes_before = std::fs::read(&brain).unwrap();
    let attached_bytes_before = std::fs::read(&attached_brain).unwrap();

    // 1. CLI `mnemo why` on `src/auth.rs` (bare path matches `file:src/auth.rs`)
    let out = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "src/auth.rs",
            "--format",
            "json",
        ],
    );
    assert!(
        out.status.success(),
        "why failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let j: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(j["status"], "known");
    assert_eq!(j["status_badge"], "[Fact]");
    let fact_ids: Vec<&str> = j["facts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert!(fact_ids.contains(&v2_id.to_string().as_str()));
    assert!(
        fact_ids.contains(&linked_id.to_string().as_str()),
        "linked record should be traversed: {fact_ids:?}"
    );
    let hist_ids: Vec<&str> = j["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert!(
        hist_ids.contains(&v1_id.to_string().as_str()),
        "superseded v1 should appear in lineage history: {hist_ids:?}"
    );
    assert_eq!(j["related_tasks"].as_array().unwrap().len(), 1);
    assert_eq!(j["related_findings"].as_array().unwrap().len(), 1);
    assert_eq!(j["related_findings"][0]["id"], "RB-050.1");
    assert_eq!(j["open_questions"].as_array().unwrap().len(), 1);

    let full_json_str = String::from_utf8_lossy(&out.stdout);
    assert!(
        !full_json_str.contains("SECRET_PRIVATE_AUTH_NOTE_DO_NOT_LEAK"),
        "private record leaked into why output"
    );
    assert!(
        !full_json_str.contains("UNVERIFIED_ZERO_DAY_AUTH_BYPASS_SECRET"),
        "unverified SECURITY finding leaked into why output"
    );

    // 2. `--as-of 2026-02-01`: before v2 existed (2026-03-15), v1 is live (unconfirmed) and v2 is absent
    let out_asof = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "src/auth.rs",
            "--as-of",
            "2026-02-01",
            "--format",
            "json",
        ],
    );
    assert!(out_asof.status.success());
    let jas: Value = serde_json::from_slice(&out_asof.stdout).unwrap();
    assert!(jas["facts"].as_array().unwrap().is_empty());
    assert_eq!(jas["unconfirmed"].as_array().unwrap().len(), 1);
    assert_eq!(jas["unconfirmed"][0]["id"], v1_id.to_string());
    assert_eq!(jas["status_badge"], "[Unknown · no confirmed Fact yet]");

    // 3. `--between 2026-03-01..2026-03-31`: RB-026.2 validity overlap includes v2, linked,
    //    and v1 (created 2026-01-10, still valid into March before supersession), while
    //    `--between 2025-12-01..2025-12-31` excludes all of them.
    let out_btw = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "src/auth.rs",
            "--between",
            "2026-03-01..2026-03-31",
            "--format",
            "json",
        ],
    );
    assert!(out_btw.status.success());
    let jb: Value = serde_json::from_slice(&out_btw.stdout).unwrap();
    assert!(!jb["history"].as_array().unwrap().is_empty());
    assert!(!jb["facts"].as_array().unwrap().is_empty());

    let out_before = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "src/auth.rs",
            "--between",
            "2025-12-01..2025-12-31",
            "--format",
            "json",
        ],
    );
    assert!(out_before.status.success());
    let jpre: Value = serde_json::from_slice(&out_before.stdout).unwrap();
    assert!(jpre["history"].as_array().unwrap().is_empty());
    assert!(jpre["facts"].as_array().unwrap().is_empty());

    // 4. Strict `[Unknown]` on unconfirmed/hypothesis-only target (`src/cache.rs`)
    let out_hyp = mnemo_cmd(
        &repo,
        &home,
        &["why", brain.to_str().unwrap(), "src/cache.rs"],
    );
    assert!(out_hyp.status.success());
    let hyp_text = String::from_utf8_lossy(&out_hyp.stdout);
    assert!(
        hyp_text.contains("[Unknown · no confirmed Fact yet]"),
        "expected unconfirmed-only unknown badge, got:\n{hyp_text}"
    );
    assert!(hyp_text.contains("[Hypothesis]"));

    // 5. Strict `[Unknown]` on unrelated query — NEVER pads with weak neighbors!
    let out_unk = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "quantum telemetry flux capacitor",
            "--format",
            "json",
        ],
    );
    assert!(out_unk.status.success());
    let ju: Value = serde_json::from_slice(&out_unk.stdout).unwrap();
    assert_eq!(ju["status"], "unknown");
    assert_eq!(ju["status_badge"], "[Unknown]");
    assert!(ju["facts"].as_array().unwrap().is_empty());
    assert!(ju["unconfirmed"].as_array().unwrap().is_empty());
    assert!(ju["hypotheses"].as_array().unwrap().is_empty());

    // 6. Read-only federated `why` across attached `--attach personal:<path>:ro`
    let attach_arg = format!("personal:{}:ro", attached_brain.display());
    let out_fed = mnemo_cmd(
        &repo,
        &home,
        &[
            "why",
            brain.to_str().unwrap(),
            "src/auth.rs",
            "--attach",
            &attach_arg,
            "--format",
            "json",
        ],
    );
    assert!(
        out_fed.status.success(),
        "federated why failed: {}",
        String::from_utf8_lossy(&out_fed.stderr)
    );
    let jfed: Value = serde_json::from_slice(&out_fed.stdout).unwrap();
    let brains_seen: Vec<&str> = jfed["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["brain"].as_str())
        .collect();
    assert!(
        brains_seen.contains(&"primary"),
        "missing primary: {brains_seen:?}"
    );
    assert!(
        brains_seen.contains(&"personal"),
        "missing personal attached brain: {brains_seen:?}"
    );

    // 7. MCP `why` parity (single + attached, framed with guide::FRAMING)
    let resps = mcp_rpc_calls(
        &repo,
        &brain,
        &["--attach", &attach_arg],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "why",
                "arguments": { "target": "src/auth.rs" }
            }}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "why",
                "arguments": { "target": "completely_unknown_xyz_target" }
            }}),
        ],
    );
    let mcp_ok = resps[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_ok.contains(guide::FEDERATED_FRAMING));
    assert!(mcp_ok.contains("[Fact | file:src/auth.rs]"));
    assert!(mcp_ok.contains("[brain=personal mode=ro]"));
    assert!(!mcp_ok.contains("SECRET_PRIVATE_AUTH_NOTE_DO_NOT_LEAK"));
    assert!(!mcp_ok.contains("UNVERIFIED_ZERO_DAY_AUTH_BYPASS_SECRET"));

    let mcp_unk = resps[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_unk.contains("[Unknown]"));

    // Prove strictly read-only on BOTH brains!
    assert_eq!(std::fs::read(&brain).unwrap(), primary_bytes_before);
    assert_eq!(
        std::fs::read(&attached_brain).unwrap(),
        attached_bytes_before
    );
}

// ---------------------------------------------------------------------------
// 2. `mnemo brief`: --since date & git-ref, --ref, --pr, privacy & redaction
// ---------------------------------------------------------------------------

#[test]
fn brief_groups_redacts_secrets_and_homes_excludes_private_and_emits_pr_trailers() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();

    run_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/auth.rs"), "// v1\n").unwrap();
    std::fs::write(repo.join("src/payments.rs"), "// v1\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "base"]);
    let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);

    // Second commit touches BOTH src/auth.rs (documented) and src/payments.rs (undocumented -> [Unknown] gap!)
    std::fs::write(repo.join("src/auth.rs"), "// v2\n").unwrap();
    std::fs::write(repo.join("src/payments.rs"), "// v2\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "update auth and payments"]);

    let brain = dir.path().join("brief.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
    db.set_author(Some("worker-a".into()));

    // Confirmed fact containing BOTH a literal home path AND a GitHub PAT secret!
    let mut auth_fact = Memory::new(
        "Auth uses Ed25519; tested from /Users/alice/work/mnemo with token ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    auth_fact
        .metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    db.remember_keyed(auth_fact, "decision.auth").unwrap();
    db.confirm_memory("decision.auth", ConfirmOpts::via("cli").by("alice"))
        .unwrap();

    // Unconfirmed fact + explicit hypothesis
    let mut hyp = Memory::new(
        "Consider caching auth claims for 60s",
        MemoryType::Semantic,
        vec![0.8, 0.2, 0.0, 0.0],
    );
    hyp.metadata
        .insert(MNEMO_META_REFS.into(), json!(["file:src/auth.rs"]));
    hyp.metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
    db.remember(hyp).unwrap();

    // Private record -> MUST NEVER APPEAR
    let mut priv_m = Memory::new(
        "PRIVATE_SALARY_DATA_DO_NOT_BRIEF",
        MemoryType::Semantic,
        vec![0.0, 1.0, 0.0, 0.0],
    );
    priv_m
        .metadata
        .insert(MNEMO_META_VISIBILITY.into(), json!("private"));
    db.remember(priv_m).unwrap();

    // Unverified SECURITY finding -> MUST NEVER APPEAR
    db.finding_add(&FindingSpec::new(
        "RB-060.1",
        "SECURITY",
        "HIGH",
        "UNVERIFIED_SECURITY_VULN_DO_NOT_BRIEF",
    ))
    .unwrap();

    // Archived raw prompt turn -> MUST NEVER APPEAR
    db.ingest_thread_with_vectors(
        "claude-code:sess-1",
        &[ThreadTurn {
            turn_id: "t1".into(),
            role: "user".into(),
            content: "RAW_USER_PROMPT_SHOULD_NEVER_BE_IN_BRIEF".into(),
            timestamp: Some(now_secs()),
        }],
        &[vec![0.0, 0.0, 1.0, 0.0]],
    )
    .unwrap();

    db.flush().unwrap();
    db.close().unwrap();
    let bytes_before = std::fs::read(&brain).unwrap();

    // 1. CLI `mnemo brief --since <base_sha> --pr`
    let out = mnemo_cmd(
        &repo,
        &home,
        &[
            "brief",
            brain.to_str().unwrap(),
            "--since",
            &base_sha,
            "--pr",
        ],
    );
    assert!(
        out.status.success(),
        "brief failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = String::from_utf8_lossy(&out.stdout);
    assert!(md.contains("## Confirmed Decisions"), "md:\n{md}");
    assert!(md.contains("[Fact | file:src/auth.rs]"), "md:\n{md}");
    assert!(md.contains("[Hypothesis]"), "md:\n{md}");
    assert!(
        md.contains("Mnemo-Ref: decision.auth"),
        "missing PR trailer:\n{md}"
    );
    assert!(
        md.contains("src/payments.rs") && md.contains("[Unknown]"),
        "expected undocumented touched file gap for src/payments.rs:\n{md}"
    );
    // Secret + home-path redaction verified!
    assert!(
        !md.contains("ghp_1234567890"),
        "GitHub token was not redacted:\n{md}"
    );
    assert!(md.contains("[redacted: github-token]"), "md:\n{md}");
    assert!(
        !md.contains("/Users/alice/"),
        "literal home path was not redacted:\n{md}"
    );
    assert!(md.contains("/Users/<user>/work/mnemo"), "md:\n{md}");
    // Strict exclusions verified!
    assert!(!md.contains("PRIVATE_SALARY_DATA_DO_NOT_BRIEF"));
    assert!(!md.contains("UNVERIFIED_SECURITY_VULN_DO_NOT_BRIEF"));
    assert!(!md.contains("RAW_USER_PROMPT_SHOULD_NEVER_BE_IN_BRIEF"));

    // 2. CLI `--ref src/auth` prefix filter excludes `src/payments.rs` gap
    let out_pfx = mnemo_cmd(
        &repo,
        &home,
        &[
            "brief",
            brain.to_str().unwrap(),
            "--since",
            &base_sha,
            "--ref",
            "src/auth",
            "--format",
            "json",
        ],
    );
    assert!(out_pfx.status.success());
    let jp: Value = serde_json::from_slice(&out_pfx.stdout).unwrap();
    assert_eq!(jp["facts"].as_array().unwrap().len(), 1);
    assert!(jp["unknowns"].as_array().unwrap().is_empty());

    // 3. MCP `brief` parity + framing
    let resps = mcp_rpc_calls(
        &repo,
        &brain,
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "brief",
                "arguments": { "since": "2026-01-01", "pr": true }
            }}),
        ],
    );
    let mcp_md = resps[1]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_md.contains(guide::FRAMING));
    assert!(mcp_md.contains("Mnemo-Ref: decision.auth"));
    assert!(!mcp_md.contains("/Users/alice/"));
    assert!(!mcp_md.contains("ghp_1234567890"));
    assert!(!mcp_md.contains("PRIVATE_SALARY_DATA_DO_NOT_BRIEF"));
    assert!(!mcp_md.contains("RAW_USER_PROMPT_SHOULD_NEVER_BE_IN_BRIEF"));

    // Verify zero git shadow branches were created and brain stayed strictly read-only.
    let branches = run_git(&repo, &["branch", "--list"]);
    assert_eq!(
        branches.lines().count(),
        1,
        "unexpected git branches: {branches}"
    );
    assert_eq!(std::fs::read(&brain).unwrap(), bytes_before);
}

// ---------------------------------------------------------------------------
// 3. `mnemo inspect`: epistemic UI API + 5-layer CSRF `POST /api/confirm`
// ---------------------------------------------------------------------------

struct Inspector {
    child: Child,
    port: u16,
    token: String,
}

impl Drop for Inspector {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_inspector(path: &Path, extra_env: &[(&str, &str)], extra_args: &[&str]) -> Inspector {
    let mut cmd = Command::new(mnemo_bin());
    cmd.args(["inspect", path.to_str().unwrap()])
        .args(extra_args)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .env_remove("MNEMO_INSPECT_READ_ONLY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn mnemo inspect");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let url = loop {
        match lines.next() {
            Some(Ok(l)) if l.starts_with("http://") => break l,
            Some(Ok(_)) => continue,
            _ => {
                let mut err = String::new();
                child
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut err)
                    .unwrap();
                panic!("inspect exited before URL: {err}");
            }
        }
    };
    std::thread::spawn(move || for _ in lines {});
    let rest = url.strip_prefix("http://127.0.0.1:").expect("loopback URL");
    let (port_s, code) = rest.split_once("/?c=").expect("code in URL");
    let port: u16 = port_s.parse().unwrap();
    let host = format!("127.0.0.1:{port}");
    let (st, _hdrs, body) = raw_http(
        port,
        &format!("GET /api/session?c={code} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(st, 200, "session exchange failed: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    Inspector {
        child,
        port,
        token: v["token"].as_str().unwrap().to_string(),
    }
}

fn raw_http(port: u16, req_bytes: &str) -> (u16, String, String) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let _ = s.write_all(req_bytes.as_bytes());
    let _ = s.flush();
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e)
                if !raw.is_empty()
                    && matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                    ) =>
            {
                break;
            }
            Err(e) => panic!("raw_http read error: {e}"),
        }
    }
    let out = String::from_utf8_lossy(&raw).into_owned();
    let status: u16 = out[9..12].parse().unwrap();
    let (hdrs, body) = out.split_once("\r\n\r\n").unwrap_or((&out, ""));
    (status, hdrs.to_string(), body.to_string())
}

#[allow(clippy::too_many_arguments)]
fn post_confirm(
    ins: &Inspector,
    host: &str,
    content_type: Option<&str>,
    origin: Option<&str>,
    sec_fetch_site: Option<&str>,
    token_hdr: Option<&str>,
    query_suffix: &str,
    body: &str,
) -> (u16, String, String) {
    let mut req = format!(
        "POST /api/confirm{query_suffix} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(ct) = content_type {
        req.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if let Some(o) = origin {
        req.push_str(&format!("Origin: {o}\r\n"));
    }
    if let Some(sfs) = sec_fetch_site {
        req.push_str(&format!("Sec-Fetch-Site: {sfs}\r\n"));
    }
    if let Some(tok) = token_hdr {
        req.push_str(&format!("X-Mnemo-Token: {tok}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(body);
    raw_http(ins.port, &req)
}

#[test]
fn inspect_epistemic_api_confirm_happy_path_read_only_modes_and_5_layer_csrf() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("inspect.mnemo");
    let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();

    // 1. Unconfirmed fact
    let unconf_id = db
        .remember(Memory::new(
            "Use zstd level 3 for archived turns",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        ))
        .unwrap();

    // 2. Hypothesis fact
    let mut hyp = Memory::new(
        "Consider raising WAL default to 16 pages",
        MemoryType::Semantic,
        vec![0.9, 0.1, 0.0, 0.0],
    );
    hyp.metadata
        .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
    let hyp_id = db.remember(hyp).unwrap();

    // 3. Keyed chain: superseded v1 -> live v2
    let (sup_id, _) = db
        .remember_keyed(
            Memory::new(
                "old spec v1",
                MemoryType::Semantic,
                vec![0.0, 1.0, 0.0, 0.0],
            ),
            "decision.spec",
        )
        .unwrap();
    let (_live_id, _) = db
        .remember_keyed(
            Memory::new(
                "new spec v2",
                MemoryType::Semantic,
                vec![0.0, 0.9, 0.1, 0.0],
            ),
            "decision.spec",
        )
        .unwrap();

    // 4. Deleted/tombstoned record
    let del_id = db
        .remember(Memory::new(
            "will be deleted",
            MemoryType::Episodic,
            vec![0.0, 0.0, 1.0, 0.0],
        ))
        .unwrap();
    db.delete(&del_id).unwrap();

    // 5. System kinds (task, essence, turn)
    let mut tspec = TaskSpec::new("system task");
    tspec.role = Some("worker".into());
    let (task, _) = db.task_add(&tspec).unwrap();
    let ess_id = db
        .essence_add(EssenceScope::Project, EssenceSection::State, "state", None)
        .unwrap();
    db.ingest_thread_with_vectors(
        "t-inspect",
        &[ThreadTurn {
            turn_id: "turn-1".into(),
            role: "user".into(),
            content: "hello".into(),
            timestamp: Some(now_secs()),
        }],
        &[vec![0.0, 0.0, 0.0, 1.0]],
    )
    .unwrap();
    let turn_id = db
        .memories()
        .unwrap()
        .into_iter()
        .find(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("turn"))
        .unwrap()
        .id;

    db.flush().unwrap();
    db.close().unwrap();

    // --- Writable inspector (default) ---
    let ins = spawn_inspector(&brain, &[], &[]);
    let host = format!("127.0.0.1:{}", ins.port);
    let good_origin = format!("http://{host}");

    // Check /api/about, /api/overview, /api/memories?epistemic=needs_confirm, /api/history
    let (st, _, about_body) = raw_http(
        ins.port,
        &format!(
            "GET /api/about?t={} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            ins.token
        ),
    );
    assert_eq!(st, 200);
    let about_j: Value = serde_json::from_str(&about_body).unwrap();
    assert_eq!(about_j["confirm_enabled"], true);
    assert_eq!(about_j["read_only"], false);

    let (st, _, ov_body) = raw_http(
        ins.port,
        &format!(
            "GET /api/overview?t={} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            ins.token
        ),
    );
    assert_eq!(st, 200);
    let ov_j: Value = serde_json::from_str(&ov_body).unwrap();
    assert_eq!(ov_j["epistemic"]["fact"], 0);
    assert_eq!(ov_j["epistemic"]["hypothesis"], 1);
    assert!(ov_j["epistemic"]["unconfirmed"].as_u64().unwrap() >= 2);

    let (st, _, mem_body) = raw_http(
        ins.port,
        &format!(
            "GET /api/memories?epistemic=needs_confirm&t={} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            ins.token
        ),
    );
    assert_eq!(st, 200);
    let mem_j: Value = serde_json::from_str(&mem_body).unwrap();
    assert!(mem_j["memories"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| matches!(m["epistemic"].as_str(), Some("unconfirmed" | "hypothesis"))));

    // --- ALL 5 CSRF DEFENSE FAILURE CASES ---
    let valid_payload = json!({ "id": unconf_id.to_string() }).to_string();

    // Layer 1: wrong Host -> 403, zero CORS headers
    let (st, hdrs, _) = post_confirm(
        &ins,
        &format!("evil.example:{}", ins.port),
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        Some(&ins.token),
        "",
        &valid_payload,
    );
    assert_eq!(st, 403, "wrong Host must be rejected");
    assert!(!hdrs.to_ascii_lowercase().contains("access-control-allow-"));

    // Layer 2: wrong Content-Type (text/plain and missing) -> 415
    for bad_ct in [
        Some("text/plain"),
        Some("application/x-www-form-urlencoded"),
        None,
    ] {
        let (st, hdrs, _) = post_confirm(
            &ins,
            &host,
            bad_ct,
            Some(&good_origin),
            Some("same-origin"),
            Some(&ins.token),
            "",
            &valid_payload,
        );
        assert_eq!(st, 415, "bad Content-Type {bad_ct:?} must be 415");
        assert!(!hdrs.to_ascii_lowercase().contains("access-control-allow-"));
    }

    // Layer 3: missing Origin, cross-origin Origin, or Sec-Fetch-Site != same-origin -> 403
    for (bad_origin, bad_sfs) in [
        (None, Some("same-origin")),
        (Some("http://evil.example"), Some("same-origin")),
        (Some(good_origin.as_str()), None),
        (Some(good_origin.as_str()), Some("cross-site")),
        (Some(good_origin.as_str()), Some("same-site")),
    ] {
        let (st, _, _) = post_confirm(
            &ins,
            &host,
            Some("application/json"),
            bad_origin,
            bad_sfs,
            Some(&ins.token),
            "",
            &valid_payload,
        );
        assert_eq!(st, 403, "origin={bad_origin:?} sfs={bad_sfs:?} must be 403");
    }

    // Layer 4: ?t= query token without header, ?t= WITH header, or wrong X-Mnemo-Token -> 403
    let q_tok = format!("?t={}", ins.token);
    let (st, _, _) = post_confirm(
        &ins,
        &host,
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        None,
        &q_tok,
        &valid_payload,
    );
    assert_eq!(st, 403, "?t= without X-Mnemo-Token must be 403");
    let (st, _, _) = post_confirm(
        &ins,
        &host,
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        Some(&ins.token),
        &q_tok,
        &valid_payload,
    );
    assert_eq!(
        st, 403,
        "?t= even with X-Mnemo-Token must be rejected on POST"
    );
    let (st, _, _) = post_confirm(
        &ins,
        &host,
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        Some("0000000000000000000000000000000000000000000000000000000000000000"),
        "",
        &valid_payload,
    );
    assert_eq!(st, 403, "wrong X-Mnemo-Token must be 403");

    // Layer 5: >4 KiB body -> 413; extra unknown JSON fields -> 400
    let big_body = format!("{{\"id\":\"{}\"}}", "A".repeat(5000));
    let (st, _, _) = post_confirm(
        &ins,
        &host,
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        Some(&ins.token),
        "",
        &big_body,
    );
    assert_eq!(st, 413, ">4 KiB body must be 413");

    let extra_field = json!({ "id": unconf_id.to_string(), "content": "injected" }).to_string();
    let (st, _, _) = post_confirm(
        &ins,
        &host,
        Some("application/json"),
        Some(&good_origin),
        Some("same-origin"),
        Some(&ins.token),
        "",
        &extra_field,
    );
    assert_eq!(st, 400, "extra JSON field must be 400");

    // --- 409 refusal on tombstone, superseded, and system-kind ULIDs ---
    for bad_id in [del_id, sup_id, task.id, ess_id, turn_id] {
        let payload = json!({ "id": bad_id.to_string() }).to_string();
        let (st, _, body) = post_confirm(
            &ins,
            &host,
            Some("application/json"),
            Some(&good_origin),
            Some("same-origin"),
            Some(&ins.token),
            "",
            &payload,
        );
        assert_eq!(
            st, 409,
            "non-confirmable record {bad_id} must return 409, got {st}: {body}"
        );
    }

    // --- Happy-path 1-click confirm for BOTH [Unconfirmed] AND [Hypothesis] ---
    for target_id in [unconf_id, hyp_id] {
        let payload = json!({ "id": target_id.to_string() }).to_string();
        let (st, hdrs, body) = post_confirm(
            &ins,
            &host,
            Some("application/json; charset=utf-8"),
            Some(&good_origin),
            Some("same-origin"),
            Some(&ins.token),
            "",
            &payload,
        );
        assert_eq!(st, 200, "confirm {target_id} failed: {body}");
        assert!(!hdrs.to_ascii_lowercase().contains("access-control-allow-"));
        let j: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(j["confirmed"], true);
        assert_eq!(j["memory"]["epistemic"], "fact");
        assert_eq!(j["memory"]["confirmed_via"], "inspect");
        assert_eq!(j["memory"]["confirmed_by"], "inspect");
    }

    // Verify persistence on disk!
    drop(ins);
    let mut ro = Mnemo::open_read_only(&brain, PW).unwrap();
    for target_id in [unconf_id, hyp_id] {
        let m = ro.get(&target_id).unwrap();
        assert!(classify_memory(&m, now_secs(), &[]).is_confirmed_fact());
        assert_eq!(
            m.metadata
                .get(MNEMO_META_CONFIRMED_VIA)
                .and_then(Value::as_str),
            Some("inspect")
        );
        assert_eq!(
            m.metadata
                .get(MNEMO_META_CONFIRMED_BY)
                .and_then(Value::as_str),
            Some("inspect")
        );
    }
    ro.close().unwrap();

    // --- `--read-only` CLI flag AND `MNEMO_INSPECT_READ_ONLY=1` refusal ---
    type ReadOnlyCase<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str]);
    let cases: [ReadOnlyCase<'_>; 2] = [
        (&[], &["--read-only"]),
        (&[("MNEMO_INSPECT_READ_ONLY", "1")], &[]),
    ];
    for (env_vars, cli_flags) in cases {
        let ro_ins = spawn_inspector(&brain, env_vars, cli_flags);
        let ro_host = format!("127.0.0.1:{}", ro_ins.port);
        let ro_origin = format!("http://{ro_host}");
        let (st, _, about_b) = raw_http(
            ro_ins.port,
            &format!(
                "GET /api/about?t={} HTTP/1.1\r\nHost: {ro_host}\r\nConnection: close\r\n\r\n",
                ro_ins.token
            ),
        );
        assert_eq!(st, 200);
        let aj: Value = serde_json::from_str(&about_b).unwrap();
        assert_eq!(aj["confirm_enabled"], false);
        assert_eq!(aj["read_only"], true);

        let (st, _, body) = post_confirm(
            &ro_ins,
            &ro_host,
            Some("application/json"),
            Some(&ro_origin),
            Some("same-origin"),
            Some(&ro_ins.token),
            "",
            &valid_payload,
        );
        assert_eq!(
            st, 403,
            "read-only inspector (env={env_vars:?}, flags={cli_flags:?}) must refuse POST /api/confirm with 403, got {st}: {body}"
        );
    }
}

#[test]
fn pathless_why_and_confirm_work_for_existing_repo_files() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    run_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("src/app.rs"), "pub fn run() {}\n").unwrap();
    std::fs::write(repo.join("index.html"), "<!doctype html>\n").unwrap();
    // Create a repo file with the same name as a memory key to exercise pathless `confirm`.
    std::fs::write(repo.join("decision.app"), "placeholder file\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-q", "-m", "init"]);

    let brain = repo.join(".git/mnemo/project.mnemo");
    std::fs::create_dir_all(brain.parent().unwrap()).unwrap();
    {
        let mut db = Mnemo::create(&brain, PW, fast_cfg(4)).unwrap();
        let mut m = Memory::new(
            "Keep app.rs pure and never block on I/O",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        m.metadata
            .insert(MNEMO_META_REFS.into(), json!(["src/app.rs"]));
        m.metadata
            .insert(MNEMO_META_EPISTEMIC.into(), json!("hypothesis"));
        db.remember_keyed(m, "decision.app").unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }

    // 1. Pathless `mnemo why src/app.rs` (existing file in repo cwd) must succeed.
    let out_why_before = mnemo_cmd(&repo, &home, &["why", "src/app.rs", "--format", "text"]);
    assert!(
        out_why_before.status.success(),
        "pathless `why src/app.rs` failed: {}",
        String::from_utf8_lossy(&out_why_before.stderr)
    );
    let txt_before = String::from_utf8_lossy(&out_why_before.stdout);
    assert!(txt_before.contains("[Hypothesis]"), "{txt_before}");
    assert!(
        txt_before.contains("[Unknown · no confirmed Fact yet]"),
        "{txt_before}"
    );

    // 2. Pathless `mnemo why index.html` (existing unanchored file) returns `[Unknown]`.
    let out_unknown = mnemo_cmd(&repo, &home, &["why", "index.html", "--format", "json"]);
    assert!(
        out_unknown.status.success(),
        "pathless `why index.html` failed: {}",
        String::from_utf8_lossy(&out_unknown.stderr)
    );
    let ju: Value = serde_json::from_slice(&out_unknown.stdout).unwrap();
    assert_eq!(ju["status"], "unknown");
    assert_eq!(ju["status_badge"], "[Unknown]");

    // 3. Pathless `mnemo confirm decision.app` succeeds even when a file `decision.app` exists.
    let out_confirm = mnemo_cmd(&repo, &home, &["confirm", "decision.app"]);
    assert!(
        out_confirm.status.success(),
        "pathless `confirm decision.app` failed: {}",
        String::from_utf8_lossy(&out_confirm.stderr)
    );

    let out_why_after = mnemo_cmd(&repo, &home, &["why", "src/app.rs", "--format", "text"]);
    assert!(
        out_why_after.status.success(),
        "pathless `why src/app.rs` after confirm failed: {}",
        String::from_utf8_lossy(&out_why_after.stderr)
    );
    let txt_after = String::from_utf8_lossy(&out_why_after.stdout);
    assert!(txt_after.contains("[Fact | src/app.rs]"), "{txt_after}");

    // 4. Single-arg `.mnemo` paths are still rejected with a clear hint.
    let out_bad_why = mnemo_cmd(&repo, &home, &["why", "foo.mnemo"]);
    assert!(!out_bad_why.status.success());
    let err_why = String::from_utf8_lossy(&out_bad_why.stderr);
    assert!(err_why.contains("looks like a brain's path"), "{err_why}");

    let out_bad_confirm = mnemo_cmd(&repo, &home, &["confirm", "foo.mnemo"]);
    assert!(!out_bad_confirm.status.success());
    let err_confirm = String::from_utf8_lossy(&out_bad_confirm.stderr);
    assert!(
        err_confirm.contains("looks like a brain's path"),
        "{err_confirm}"
    );
}
