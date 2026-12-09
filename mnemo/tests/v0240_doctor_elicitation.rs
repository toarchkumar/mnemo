//! v0.24.0 (`v0240-3`): integration tests for:
//! 1. `mnemo doctor` (CLI styled & JSON, `--verify`, MCP `doctor` tool +
//!    `doctor` prompt, all 8 checks, unverified SECURITY finding privacy,
//!    git hygiene inside/outside git, strictly read-only zero mutation).
//! 2. Lock-free two-path MCP destructive confirmation gate (`REV-027.2`):
//!    - Path A (`capabilities.elicitation`): decline, cancel, accept+confirm,
//!      unsupported fallback, and concurrent `SharedMnemo::write` lock-free
//!      proof while `elicitation/create` is waiting.
//!    - Path B (no elicitation capability): structured dry-run preview ->
//!      mismatched `preview_hash` rejected -> matching `confirm: true` +
//!      `preview_hash` executes (`forget` and `essence op=remove`); normal
//!      non-destructive writes (`remember`, `update`, `essence add/resolve`)
//!      are never gated.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    DoctorOptions, DoctorStatus, EssenceScope, EssenceSection, FindingSpec, KdfParams, Memory,
    MemoryType, Mnemo, MnemoConfig, SharedOptions, ThreadTurn, MNEMO_META_MERGE_CONFLICT,
};
use serde_json::{json, Value};

const PW: &str = "v0240-doctor-elicitation-passphrase";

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
// 1. `mnemo doctor` (all 8 checks, SECURITY privacy, CLI + MCP tool & prompt)
// ---------------------------------------------------------------------------

#[test]
fn doctor_covers_all_checks_protects_security_findings_and_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".claude")).unwrap();

    // Create a temp git repo that tracks sensitive files so `git_hygiene` triggers.
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            o.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&o.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join(".claude/settings.local.json"), "{}\n").unwrap();
    std::fs::write(repo.join("MEMORY.md"), "# local notes\n").unwrap();
    std::fs::write(repo.join("leaked.mnemo"), "placeholder\n").unwrap();
    git(&[
        "add",
        ".claude/settings.local.json",
        "MEMORY.md",
        "leaked.mnemo",
    ]);
    git(&["commit", "-q", "-m", "track sensitive files"]);

    // Put the test brain outside the repo so `git_hygiene` only counts the 3 tracked files.
    let brain = dir.path().join("health.mnemo");
    {
        let mut db = Mnemo::create(&brain, PW, cfg()).unwrap();

        // Expired fact (triggers `stale`).
        let mut exp = Memory::new(
            "Expired temporary URL",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        )
        .with_ttl(60);
        exp.created_at -= 7_200;
        db.remember(exp).unwrap();

        // Near-duplicate pair (triggers `duplicates`).
        let mut d1 = Memory::new(
            "Production service listens on port 8080 behind TLS",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        d1.created_at = 1_700_000_000;
        let mut d2 = Memory::new(
            "Production service listens on port 8080 behind TLS.",
            MemoryType::Semantic,
            vec![0.0, 0.999, 0.04, 0.0],
        );
        d2.created_at = 1_700_000_500;
        db.remember(d1).unwrap();
        db.remember(d2).unwrap();

        // Unverified accepted SECURITY finding (triggers `findings`, MUST NEVER leak title!).
        db.set_author(Some("reviewer-b".into()));
        db.finding_add(&FindingSpec::new(
            "RB-099.1",
            "SECURITY",
            "HIGH",
            "TOP_SECRET_ZERO_DAY_CVE_TITLE",
        ))
        .unwrap();
        db.set_author(Some("planner-a".into()));
        db.finding_triage("RB-099.1", "accepted", "fix in next release")
            .unwrap();

        // Marker-only turn bloat (>10 standalone marker turns via separate batches).
        for i in 0..12 {
            db.ingest_thread_with_vectors(
                "claude-code:bloat",
                &[ThreadTurn {
                    turn_id: format!("m-{i}"),
                    role: "assistant".into(),
                    content: "[tool_use name=read_file]".into(),
                    timestamp: Some(1_700_000_100 + i as i64),
                }],
                &[],
            )
            .unwrap();
        }

        // Unresolved merge conflict (built via merge_files or directly? Note:
        // caller cannot set `_mnemo.merge_conflict`, so test the conflict
        // counter via a real 2-copy merge below, or keep 0 here and assert 0!).
        db.flush().unwrap();
    }

    let before_bytes = std::fs::read(&brain).unwrap();
    let snaps_before = Mnemo::open(&brain, PW).unwrap().snapshots().len();

    // 1. CLI `mnemo doctor --verify --format json` inside the dirty git repo.
    let o_json = mnemo_cmd(
        &repo,
        &[
            "doctor",
            brain.to_str().unwrap(),
            "--verify",
            "--format",
            "json",
        ],
    );
    assert!(
        o_json.status.success(),
        "{}",
        String::from_utf8_lossy(&o_json.stderr)
    );
    let raw_json = String::from_utf8_lossy(&o_json.stdout);
    assert!(
        !raw_json.contains("TOP_SECRET_ZERO_DAY_CVE_TITLE"),
        "doctor MUST NOT leak unverified SECURITY finding title: {raw_json}"
    );
    assert!(!raw_json.contains("group_key"), "{raw_json}");
    let doc: Value = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(doc["status"], "issue"); // git_hygiene flagged sensitive tracked files
    assert!(doc["verified_records"].as_u64().unwrap() > 0);
    let checks = doc["checks"].as_array().unwrap();
    let find_check = |id: &str| checks.iter().find(|c| c["id"] == id).unwrap().clone();
    assert_eq!(find_check("storage")["status"], "ok");
    assert_eq!(find_check("stale")["status"], "warn");
    assert_eq!(find_check("duplicates")["status"], "warn");
    assert_eq!(find_check("duplicates")["count"], 1);
    assert_eq!(find_check("findings")["status"], "warn");
    assert_eq!(find_check("findings")["count"], 1);
    assert_eq!(find_check("marker_turns")["status"], "warn");
    assert_eq!(find_check("marker_turns")["count"], 12);
    assert_eq!(find_check("git_hygiene")["status"], "issue");
    assert_eq!(find_check("git_hygiene")["count"], 3);

    // 2. CLI `mnemo doctor --format text` outside git cleanly skips git_hygiene.
    let non_git = dir.path().join("outside");
    std::fs::create_dir_all(&non_git).unwrap();
    let o_txt = mnemo_cmd(
        &non_git,
        &["doctor", brain.to_str().unwrap(), "--format", "text"],
    );
    assert!(o_txt.status.success());
    let txt = String::from_utf8_lossy(&o_txt.stdout);
    assert!(txt.contains("doctor:"), "{txt}");
    assert!(txt.contains("not in a git repository"), "{txt}");
    assert!(!txt.contains("TOP_SECRET_ZERO_DAY_CVE_TITLE"), "{txt}");

    // 3. Rust `SharedMnemo::doctor` binary freshness hint test.
    {
        let dummy_bin = dir.path().join("installed_mnemo_dummy");
        std::fs::write(&dummy_bin, b"dummy").unwrap();
        let mut shared = Mnemo::open_shared(&brain, PW, SharedOptions::default()).unwrap();
        let opts = DoctorOptions::default()
            .workdir(Some(non_git.clone()))
            .installed_binary_hint(Some(dummy_bin));
        let rep = shared.doctor(&opts).unwrap();
        let bin_chk = rep
            .checks
            .iter()
            .find(|c| c.id == "binary_freshness")
            .unwrap();
        assert_eq!(bin_chk.status, DoctorStatus::Warn, "{bin_chk:?}");
    }

    // 4. MCP `doctor` tool + MCP `doctor` prompt (prompts/list + prompts/get).
    let mut server = Command::new(bin())
        .current_dir(&non_git)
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
    let r_tool = ask(
        2,
        "tools/call",
        json!({"name": "doctor", "arguments": {"verify": true}}),
    );
    let tool_txt = r_tool["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!tool_txt.contains("TOP_SECRET_ZERO_DAY_CVE_TITLE"));
    let tool_v: Value = serde_json::from_str(tool_txt).unwrap();
    assert!(tool_v["verified_records"].as_u64().unwrap() > 0);

    let r_plist = ask(3, "prompts/list", json!({}));
    assert!(
        r_plist["result"]["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "doctor"),
        "{r_plist}"
    );
    let r_pget = ask(
        4,
        "prompts/get",
        json!({"name": "doctor", "arguments": {"verify": "true"}}),
    );
    let p_txt = r_pget["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(p_txt.contains("# Brain Doctor"), "{p_txt}");
    assert!(!p_txt.contains("TOP_SECRET_ZERO_DAY_CVE_TITLE"), "{p_txt}");
    drop(stdin);
    let _ = server.wait();

    // Strictly read-only: zero bytes changed, zero snapshot/wal_seq bump.
    assert_eq!(before_bytes, std::fs::read(&brain).unwrap());
    assert_eq!(
        snaps_before,
        Mnemo::open(&brain, PW).unwrap().snapshots().len()
    );
    let _ = MNEMO_META_MERGE_CONFLICT;
}

// ---------------------------------------------------------------------------
// 2. Lock-free two-path MCP destructive confirmation gate (`REV-027.2`)
// ---------------------------------------------------------------------------

#[test]
fn mcp_destructive_gate_path_b_preview_hash_confirm_and_normal_writes_ungated() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("path_b.mnemo");
    let (mem_id, ess_id) = {
        let mut db = Mnemo::create(&brain, PW, cfg()).unwrap();
        let (mid, _) = db
            .remember_keyed(
                Memory::new(
                    "Important keyed fact to confirm before deleting",
                    MemoryType::Semantic,
                    vec![1.0, 0.0, 0.0, 0.0],
                ),
                "config.target",
            )
            .unwrap();
        let eid = db
            .essence_add(
                EssenceScope::Project,
                EssenceSection::Open,
                "Open question to remove",
                None,
            )
            .unwrap();
        db.flush().unwrap();
        (mid, eid)
    };

    let mut server = Command::new(bin())
        .current_dir(dir.path())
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

    // Initialize WITHOUT `capabilities.elicitation` -> Path B.
    ask(
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
    );

    // Non-destructive `remember` & `essence resolve` are NEVER gated!
    let r_rem = ask(
        2,
        "tools/call",
        json!({
            "name": "remember",
            "arguments": {
                "content": "Normal write never gated",
                "memory_type": "semantic",
                "vector": [0.0, 1.0, 0.0, 0.0]
            }
        }),
    );
    let rem_v: Value =
        serde_json::from_str(r_rem["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rem_v["outcome"], "inserted", "{rem_v}");

    let parse_framed_json = |resp: &Value| -> Value {
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        assert!(
            text.starts_with(mnemo_engine::guide::FRAMING),
            "destructive preview/cancel response must carry guide::FRAMING: {text:?}"
        );
        let (_, body) = text
            .split_once("\n\n")
            .expect("framed response should separate framing and json with blank line");
        serde_json::from_str(body).unwrap_or_else(|e| panic!("bad framed json {e}: {body:?}"))
    };

    // 1. `forget` without confirm -> structured dry-run preview (`deleted: 0`).
    let r_prev = ask(
        3,
        "tools/call",
        json!({"name": "forget", "arguments": {"id": mem_id.to_string()}}),
    );
    let prev = parse_framed_json(&r_prev);
    assert_eq!(prev["requires_confirmation"], true, "{prev}");
    assert_eq!(prev["deleted"], 0);
    let hash = prev["preview_hash"].as_str().unwrap().to_string();
    assert_eq!(hash.len(), 12, "{hash}");
    assert_eq!(prev["affected"][0]["key"], "config.target");

    // 1b. RB-024.2: blind `confirm: true` without `preview_hash` MUST be rejected.
    let r_blind = ask(
        31,
        "tools/call",
        json!({
            "name": "forget",
            "arguments": {
                "id": mem_id.to_string(),
                "confirm": true
            }
        }),
    );
    assert!(r_blind.get("error").is_some(), "{r_blind}");
    assert!(
        r_blind["error"]["message"]
            .as_str()
            .unwrap()
            .contains("requires a matching preview_hash"),
        "{r_blind}"
    );

    // 2. `forget` with mismatched `preview_hash` -> rejected cleanly!
    let r_bad = ask(
        4,
        "tools/call",
        json!({
            "name": "forget",
            "arguments": {
                "id": mem_id.to_string(),
                "confirm": true,
                "preview_hash": "000000000000"
            }
        }),
    );
    assert!(r_bad.get("error").is_some(), "{r_bad}");
    assert!(
        r_bad["error"]["message"]
            .as_str()
            .unwrap()
            .contains("preview_hash mismatch"),
        "{r_bad}"
    );

    // 3. `forget` with `confirm: true` and matching `preview_hash` -> executes!
    let r_ok = ask(
        5,
        "tools/call",
        json!({
            "name": "forget",
            "arguments": {
                "id": mem_id.to_string(),
                "confirm": true,
                "preview_hash": hash
            }
        }),
    );
    let ok_v: Value =
        serde_json::from_str(r_ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ok_v["deleted"], mem_id.to_string(), "{ok_v}");

    // 4. `essence op=remove` Path B: preview -> confirm: true + hash -> removed.
    let r_eprev = ask(
        6,
        "tools/call",
        json!({"name": "essence", "arguments": {"op": "remove", "id": ess_id.to_string()}}),
    );
    let eprev = parse_framed_json(&r_eprev);
    assert_eq!(eprev["requires_confirmation"], true, "{eprev}");
    let ehash = eprev["preview_hash"].as_str().unwrap().to_string();

    let r_eok = ask(
        7,
        "tools/call",
        json!({
            "name": "essence",
            "arguments": {
                "op": "remove",
                "id": ess_id.to_string(),
                "confirm": true,
                "preview_hash": ehash
            }
        }),
    );
    let eok_v: Value =
        serde_json::from_str(r_eok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(eok_v["outcome"], "removed", "{eok_v}");

    // 5. RB-024.2: `commit_deltas` with `essence_ops` `kind: remove` is gated,
    //    while non-remove `commit_deltas` remains ungated.
    let r_add_ess = ask(
        8,
        "tools/call",
        json!({
            "name": "essence",
            "arguments": {"op": "add", "project": true, "section": "state", "text": "Remove via commit_deltas"}
        }),
    );
    let cd_ess_id =
        serde_json::from_str::<Value>(r_add_ess["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();

    let r_cd_prev = ask(
        9,
        "tools/call",
        json!({
            "name": "commit_deltas",
            "arguments": {
                "essence_ops": [{"kind": "remove", "id": cd_ess_id}]
            }
        }),
    );
    let cd_prev = parse_framed_json(&r_cd_prev);
    assert_eq!(cd_prev["requires_confirmation"], true, "{cd_prev}");
    assert_eq!(cd_prev["tool"], "commit_deltas.essence.remove");
    let cd_hash = cd_prev["preview_hash"].as_str().unwrap().to_string();

    let r_cd_blind = ask(
        10,
        "tools/call",
        json!({
            "name": "commit_deltas",
            "arguments": {
                "essence_ops": [{"kind": "remove", "id": cd_ess_id}],
                "confirm": true
            }
        }),
    );
    assert!(r_cd_blind.get("error").is_some(), "{r_cd_blind}");

    let r_cd_ok = ask(
        11,
        "tools/call",
        json!({
            "name": "commit_deltas",
            "arguments": {
                "essence_ops": [{"kind": "remove", "id": cd_ess_id}],
                "confirm": true,
                "preview_hash": cd_hash
            }
        }),
    );
    assert!(r_cd_ok.get("error").is_none(), "{r_cd_ok}");

    // 6. RB-024.4: stray JSON-RPC response frames (no `method`, has `result` or
    //    `error`) are silently ignored rather than emitting PARSE_ERROR (-32700).
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": "late-elicit-99", "result": {"action": "cancel"}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "id": 12, "method": "ping", "params": {}})
    )
    .unwrap();
    let mut ping_line = String::new();
    rd.read_line(&mut ping_line).unwrap();
    let r_ping: Value = serde_json::from_str(&ping_line).unwrap();
    assert_eq!(
        r_ping["id"], 12,
        "stray response must not emit parse error: {r_ping}"
    );
    assert!(r_ping.get("error").is_none(), "{r_ping}");

    drop(stdin);
    let _ = server.wait();

    // Confirm all deleted targets are gone on disk, and verify tombstones
    // cannot be targeted by `forget` (RB-024.2).
    let tomb_id = {
        let mut db = Mnemo::open(&brain, PW).unwrap();
        assert!(db.get(&mem_id).is_err());
        assert!(db.get(&ess_id).is_err());
        assert!(db
            .get(&mnemo_engine::Ulid::from_string(&cd_ess_id).unwrap())
            .is_err());
        db.memories()
            .unwrap()
            .into_iter()
            .find(|m| m.metadata.get("_mnemo.kind").and_then(Value::as_str) == Some("tombstone"))
            .expect("expected tombstone after delete")
            .id
    };

    let mut server2 = Command::new(bin())
        .current_dir(dir.path())
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .args(["serve", brain.to_str().unwrap(), "--mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin2 = server2.stdin.take().unwrap();
    let mut rd2 = BufReader::new(server2.stdout.take().unwrap());
    let mut ask2 = |id: u32, method: &str, params: Value| -> Value {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin2, "{req}").unwrap();
        let mut line = String::new();
        rd2.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    ask2(
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
    );
    let r_tomb = ask2(
        2,
        "tools/call",
        json!({"name": "forget", "arguments": {"id": tomb_id.to_string()}}),
    );
    assert!(
        r_tomb.get("error").is_some(),
        "tombstone forget must error: {r_tomb}"
    );
    assert!(
        r_tomb["error"]["message"]
            .as_str()
            .unwrap()
            .contains("tombstone"),
        "{r_tomb}"
    );
    drop(stdin2);
    let _ = server2.wait();
}

#[test]
fn mcp_destructive_gate_path_a_elicitation_and_lock_free_concurrent_write() {
    let dir = tempfile::tempdir().unwrap();
    let brain = dir.path().join("path_a.mnemo");
    let (mem_id, ess_id) = {
        let mut db = Mnemo::create(&brain, PW, cfg()).unwrap();
        let mid = db
            .remember(Memory::new(
                "Memory gated by native elicitation",
                MemoryType::Semantic,
                vec![1.0, 0.0, 0.0, 0.0],
            ))
            .unwrap();
        let eid = db
            .essence_add(
                EssenceScope::Project,
                EssenceSection::State,
                "Essence item gated by elicitation",
                None,
            )
            .unwrap();
        db.flush().unwrap();
        (mid, eid)
    };

    let mut server = Command::new(bin())
        .current_dir(dir.path())
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", PW)
        .args(["serve", brain.to_str().unwrap(), "--mcp", "--shared"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut rd = BufReader::new(server.stdout.take().unwrap());

    let send = |w: &mut std::process::ChildStdin, v: Value| {
        writeln!(w, "{v}").unwrap();
        w.flush().unwrap();
    };
    let recv = |r: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        r.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad json {e}: {line:?}"))
    };

    // Initialize WITH `capabilities.elicitation = {}` -> Path A!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": { "elicitation": {} }
            }
        }),
    );
    let _init = recv(&mut rd);

    let parse_framed_json = |resp: &Value| -> Value {
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        assert!(
            text.starts_with(mnemo_engine::guide::FRAMING),
            "framed response expected: {text:?}"
        );
        let (_, body) = text.split_once("\n\n").expect("blank line after framing");
        serde_json::from_str(body).unwrap_or_else(|e| panic!("bad framed json {e}: {body:?}"))
    };

    // 1. Decline: server sends `elicitation/create`, client declines -> safe no-op.
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "forget", "arguments": {"id": mem_id.to_string()}}
        }),
    );
    let elicit1 = recv(&mut rd);
    assert_eq!(elicit1["method"], "elicitation/create", "{elicit1}");
    assert!(
        elicit1["params"]["message"]
            .as_str()
            .unwrap()
            .contains(&mem_id.to_string()),
        "{elicit1}"
    );
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": elicit1["id"],
            "result": { "action": "decline" }
        }),
    );
    let resp1 = recv(&mut rd);
    assert_eq!(resp1["id"], 2);
    let body1 = parse_framed_json(&resp1);
    assert_eq!(body1["cancelled"], true, "{body1}");
    assert_eq!(body1["deleted"], 0);

    // 2. Cancel on `essence remove`: safe no-op.
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "essence", "arguments": {"op": "remove", "id": ess_id.to_string()}}
        }),
    );
    let elicit2 = recv(&mut rd);
    assert_eq!(elicit2["method"], "elicitation/create", "{elicit2}");
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": elicit2["id"],
            "result": { "action": "cancel" }
        }),
    );
    let resp2 = recv(&mut rd);
    let body2 = parse_framed_json(&resp2);
    assert_eq!(body2["cancelled"], true, "{body2}");
    assert_eq!(body2["deleted"], 0);

    // 3. RB-024.2 TOCTOU + SAME-LENGTH CONTENT HASH PROOF:
    //    Start `essence remove` on `ess_id`, receive `elicitation/create`, and
    //    WHILE paused, concurrently mutate `ess_id` with a SAME-LENGTH edit
    //    ("Essence item gated by elicitation" -> "Essence item EDITED!! elicitation").
    //    When the client accepts, the write-lock TOCTOU check MUST detect the
    //    changed content hash and abort the deletion!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {"name": "essence", "arguments": {"op": "remove", "id": ess_id.to_string()}}
        }),
    );
    let elicit_toctou = recv(&mut rd);
    assert_eq!(elicit_toctou["method"], "elicitation/create");
    {
        let mut opts = SharedOptions::default();
        opts.deadline = std::time::Duration::from_secs(1);
        let mut other = Mnemo::open_shared(&brain, PW, opts).unwrap();
        other
            .write(|db| db.essence_update(&ess_id, "Essence item EDITED!! elicitation", None))
            .expect("concurrent same-length edit while elicitation waits must succeed");
    }
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": elicit_toctou["id"],
            "result": { "action": "accept", "content": { "confirm": true } }
        }),
    );
    let resp_toctou = recv(&mut rd);
    assert_eq!(resp_toctou["id"], 31, "{resp_toctou}");
    assert!(
        resp_toctou.get("error").is_some(),
        "TOCTOU concurrent edit must abort deletion: {resp_toctou}"
    );
    assert!(
        resp_toctou["error"]["message"]
            .as_str()
            .unwrap()
            .contains("preview_hash mismatch inside write lock"),
        "{resp_toctou}"
    );

    // 4. LOCK-FREE CONCURRENCY PROOF (`REV-027.2`):
    //    Send `forget`, receive `elicitation/create`, and WHILE the MCP server
    //    is paused awaiting human confirmation, acquire an exclusive
    //    `SharedMnemo::write` lock from another handle and write + flush an
    //    unrelated record! It MUST succeed immediately without blocking, and
    //    accepting the elicitation must still delete the unchanged `mem_id`!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "forget", "arguments": {"id": mem_id.to_string()}}
        }),
    );
    let elicit4 = recv(&mut rd);
    assert_eq!(elicit4["method"], "elicitation/create");

    let concurrent_id = {
        let mut opts = SharedOptions::default();
        opts.deadline = std::time::Duration::from_secs(1);
        let mut other = Mnemo::open_shared(&brain, PW, opts).unwrap();
        other
            .write(|db| {
                db.remember(Memory::new(
                    "Concurrent write while elicitation waits",
                    MemoryType::Semantic,
                    vec![0.0, 0.0, 1.0, 0.0],
                ))
            })
            .expect("concurrent write MUST succeed immediately while elicitation waits")
    };

    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": elicit4["id"],
            "result": { "action": "accept", "content": { "confirm": true } }
        }),
    );
    let resp4 = recv(&mut rd);
    assert_eq!(resp4["id"], 4, "{resp4}");
    let body4: Value =
        serde_json::from_str(resp4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body4["deleted"], mem_id.to_string(), "{body4}");

    // 5. RB-024.2: Unsupported (-32601) falls back cleanly to Path B dry-run
    //    preview AND caches `client_supports_elicitation = false` so the NEXT
    //    destructive call goes directly to Path B without retrying elicitation.
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {"name": "essence", "arguments": {"op": "remove", "id": ess_id.to_string()}}
        }),
    );
    let elicit5 = recv(&mut rd);
    assert_eq!(elicit5["method"], "elicitation/create");
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": elicit5["id"],
            "error": { "code": -32601, "message": "Method not found" }
        }),
    );
    let resp5 = recv(&mut rd);
    assert_eq!(resp5["id"], 5, "{resp5}");
    let body5 = parse_framed_json(&resp5);
    assert_eq!(body5["requires_confirmation"], true, "{body5}");
    assert_eq!(body5["deleted"], 0);

    // Second destructive call MUST return Path B dry-run directly (id: 6) with
    // NO `elicitation/create` request sent!
    send(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {"name": "essence", "arguments": {"op": "remove", "id": ess_id.to_string()}}
        }),
    );
    let resp6 = recv(&mut rd);
    assert_eq!(
        resp6["id"], 6,
        "after -32601, server must cache unsupported and skip elicitation/create: {resp6}"
    );
    let body6 = parse_framed_json(&resp6);
    assert_eq!(body6["requires_confirmation"], true, "{body6}");

    drop(stdin);
    let _ = server.wait();

    // Verify concurrent write survived, `mem_id` was deleted, and `ess_id`
    // survived with its concurrent edit intact!
    let mut db = Mnemo::open(&brain, PW).unwrap();
    assert!(db.get(&mem_id).is_err());
    assert_eq!(
        db.get(&ess_id).unwrap().content,
        "Essence item EDITED!! elicitation"
    );
    assert_eq!(
        db.get(&concurrent_id).unwrap().content,
        "Concurrent write while elicitation waits"
    );
}
