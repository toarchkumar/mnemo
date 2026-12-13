//! v0.28.0 PR 1 (`v0280-1`, `REV-034.1`, `REV-035.2`, `REV-036.1`) integration
//! tests covering:
//! 1. Atomic provenance commits (`Mnemo::commit_deltas`, CLI `mnemo commit`,
//!    MCP `commit_deltas`), duplicate-key rejection, `hypothesis`+`confirm`
//!    rejection, `RB-027.1` keyed confirm idempotency, strict `event_id`
//!    replay idempotency vs conflict refusal, and `--dry-run` zero-write checks.
//! 2. `mnemo history` and `mnemo why` surfacing `event_id`, `commit_message`,
//!    and coupled sibling keys without leaking `visibility: "private"` records.
//! 3. Zero-preamble onboarding (`--hook-budget 0` zero-open short-circuit on
//!    Antigravity vs other editors; `mnemo onboard --no-start-hook` / bare
//!    re-run persistence / `--start-hook` / `--undo` across all 5 hook-capable
//!    editors + clean no-op on MCP-only VS Code & Gemini CLI).

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use mnemo_engine::{
    CommitBatch, KdfParams, KeyedMemory, Memory, MemoryType, Mnemo, MnemoConfig, WhyOptions,
    MNEMO_META_AS_OF, MNEMO_META_COMMIT_MESSAGE, MNEMO_META_CONFIRMED_AT, MNEMO_META_CONFIRMED_BY,
    MNEMO_META_EPISTEMIC, MNEMO_META_EVENT_DIGEST, MNEMO_META_EVENT_ID, MNEMO_META_LINKS,
    MNEMO_META_PINNED, MNEMO_META_PIN_SCOPE, MNEMO_META_REFS, MNEMO_META_REVIEW_BY,
    MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};
use tempfile::tempdir;

fn fast_cfg(dims: usize) -> MnemoConfig {
    MnemoConfig {
        dimensions: dims,
        kdf: KdfParams::fast(),
        ..Default::default()
    }
}

fn vec4(a: f32, b: f32, c: f32, d: f32) -> Vec<f32> {
    vec![a, b, c, d]
}

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

// ---------------------------------------------------------------------------
// 1. Core Mnemo::commit_deltas provenance, validation, idempotency, dry-run
// ---------------------------------------------------------------------------

#[test]
fn commit_deltas_rejects_duplicate_keys_and_hypothesis_confirm_atomically() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("val.mnemo");
    let mut db = Mnemo::create(&path, "pw", fast_cfg(4)).unwrap();
    let before = db.stats().unwrap().memories;

    // Duplicate non-empty keys in one batch -> rejected, zero writes.
    let dup_batch = CommitBatch {
        facts: vec![
            KeyedMemory::new(
                Memory::new("first", MemoryType::Semantic, vec4(1.0, 0.0, 0.0, 0.0)),
                Some("tax.fed".into()),
            ),
            KeyedMemory::new(
                Memory::new("second", MemoryType::Semantic, vec4(0.0, 1.0, 0.0, 0.0)),
                Some("tax.fed".into()),
            ),
        ],
        ..Default::default()
    };
    let err = db.commit_deltas(dup_batch).unwrap_err();
    assert!(
        err.to_string().contains("duplicate key"),
        "expected duplicate key error, got: {err}"
    );
    assert_eq!(db.stats().unwrap().memories, before);

    // Conflicting epistemic='hypothesis' + confirm=true -> rejected, zero writes.
    let mut hyp_mem = Memory::new("tentative", MemoryType::Semantic, vec4(0.0, 1.0, 0.0, 0.0));
    hyp_mem.metadata.insert(
        MNEMO_META_EPISTEMIC.into(),
        Value::String("hypothesis".into()),
    );
    let mut km_bad = KeyedMemory::new(hyp_mem, Some("tax.hyp".into()));
    km_bad.confirm = true;
    let hyp_batch = CommitBatch {
        facts: vec![
            KeyedMemory::new(
                Memory::new(
                    "valid first",
                    MemoryType::Semantic,
                    vec4(1.0, 0.0, 0.0, 0.0),
                ),
                Some("tax.ok".into()),
            ),
            km_bad,
        ],
        ..Default::default()
    };
    let err = db.commit_deltas(hyp_batch).unwrap_err();
    assert!(
        err.to_string().contains("hypothesis") && err.to_string().contains("confirm"),
        "expected hypothesis+confirm conflict error, got: {err}"
    );
    assert_eq!(db.stats().unwrap().memories, before);

    // Forged engine-internal `_mnemo.confirmed_at` in raw metadata -> rejected, zero writes.
    let mut forged = Memory::new("forged", MemoryType::Semantic, vec4(1.0, 0.0, 0.0, 0.0));
    forged
        .metadata
        .insert(MNEMO_META_CONFIRMED_AT.into(), json!(1_700_000_000));
    let forged_batch = CommitBatch {
        facts: vec![KeyedMemory::new(forged, Some("tax.forged".into()))],
        ..Default::default()
    };
    assert!(db.commit_deltas(forged_batch).is_err());
    assert_eq!(db.stats().unwrap().memories, before);
}

#[test]
fn commit_deltas_event_id_strict_replay_idempotency_conflict_and_keyed_confirm() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("idem.mnemo");
    let mut db = Mnemo::create(&path, "pw", fast_cfg(4)).unwrap();

    let payload = json!({
        "event_id": "evt-2026-q4",
        "commit_message": "Record Q4 federal + state estimated tax",
        "facts": [
            {
                "key": "tax.2026.fed",
                "content": "Paid Q4 federal estimated tax $4,200",
                "vector": [1.0, 0.0, 0.0, 0.0],
                "refs": ["file:ledger/2026-q4.md"],
                "links": ["tax.2026.state"],
                "confirm": true,
                "confirmed_by": "cpa-alice",
                "as_of": "2026-12-01",
                "review_by": "2027-04-15",
                "expires": "365d",
                "visibility": "team",
                "pinned": true,
                "pin_scope": "always"
            },
            {
                "key": "tax.2026.state",
                "content": "Paid Q4 state estimated tax $1,100",
                "vector": [0.0, 1.0, 0.0, 0.0],
                "refs": ["file:ledger/2026-q4.md"],
                "confirm": true,
                "confirmed_by": "cpa-alice",
                "visibility": "team"
            },
            {
                "key": "tax.2026.private_note",
                "content": "Private bank routing audit note",
                "vector": [0.0, 0.0, 1.0, 0.0],
                "visibility": "private"
            }
        ]
    });

    // Dry-run first: zero disk writes, accurate planned counts.
    let snaps_before = db.snapshots().len();
    let mems_before = db.stats().unwrap().memories;
    let mut dry_batch = mnemo_engine::parse_commit_batch_json(&payload, None, "cli").unwrap();
    dry_batch.dry_run = true;
    let dry_rep = db.commit_deltas(dry_batch).unwrap();
    assert!(dry_rep.dry_run);
    assert!(!dry_rep.already_applied);
    assert_eq!(dry_rep.facts_added, 3);
    assert!(dry_rep.txn_id.is_none());
    assert_eq!(db.snapshots().len(), snaps_before);
    assert_eq!(db.stats().unwrap().memories, mems_before);

    // Live commit: single flush/snapshot txn_id + full provenance fields stamped.
    let batch = mnemo_engine::parse_commit_batch_json(&payload, None, "cli").unwrap();
    let rep = db.commit_deltas(batch).unwrap();
    assert!(!rep.dry_run);
    assert!(!rep.already_applied);
    assert_eq!(rep.facts_added, 3);
    assert_eq!(rep.facts_superseded, 0);
    assert_eq!(rep.facts_unchanged, 0);
    assert!(rep.txn_id.is_some());
    assert_eq!(rep.event_id.as_deref(), Some("evt-2026-q4"));
    assert_eq!(
        rep.commit_message.as_deref(),
        Some("Record Q4 federal + state estimated tax")
    );
    assert!(rep.event_digest.as_ref().is_some_and(|d| d.len() == 64));
    assert_eq!(db.snapshots().len(), snaps_before + 1);

    // Inspect stored provenance metadata on tax.2026.fed.
    let fed = db
        .history("tax.2026.fed", None)
        .unwrap()
        .into_iter()
        .next()
        .expect("live fed");
    assert_eq!(fed.memory_type, MemoryType::Semantic);
    assert_eq!(fed.ttl_secs, Some(365 * 86_400));
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_EPISTEMIC)
            .and_then(Value::as_str),
        Some("fact")
    );
    let confirmed_at_1 = fed
        .metadata
        .get(MNEMO_META_CONFIRMED_AT)
        .and_then(Value::as_i64)
        .expect("confirmed_at");
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_CONFIRMED_BY)
            .and_then(Value::as_str),
        Some("cpa-alice")
    );
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_EVENT_ID)
            .and_then(Value::as_str),
        Some("evt-2026-q4")
    );
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_COMMIT_MESSAGE)
            .and_then(Value::as_str),
        Some("Record Q4 federal + state estimated tax")
    );
    assert!(fed.metadata.get(MNEMO_META_EVENT_DIGEST).is_some());
    assert_eq!(
        fed.metadata.get(MNEMO_META_PINNED).and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_PIN_SCOPE)
            .and_then(Value::as_str),
        Some("always")
    );
    assert_eq!(
        fed.metadata
            .get(MNEMO_META_VISIBILITY)
            .and_then(Value::as_str),
        Some("team")
    );
    assert!(fed.metadata.get(MNEMO_META_AS_OF).is_some());
    assert!(fed.metadata.get(MNEMO_META_REVIEW_BY).is_some());
    assert!(fed.metadata.get(MNEMO_META_REFS).is_some());
    assert!(fed.metadata.get(MNEMO_META_LINKS).is_some());

    // Strict replay with identical canonical payload -> already_applied=true, zero writes.
    let snaps_after = db.snapshots().len();
    let mems_after = db.stats().unwrap().memories;
    let replay_batch = mnemo_engine::parse_commit_batch_json(&payload, None, "cli").unwrap();
    let replay_rep = db.commit_deltas(replay_batch).unwrap();
    assert!(replay_rep.already_applied);
    assert_eq!(replay_rep.facts_added, 0);
    assert_eq!(replay_rep.facts_unchanged, 3);
    assert!(replay_rep.txn_id.is_none());
    assert_eq!(db.snapshots().len(), snaps_after);
    assert_eq!(db.stats().unwrap().memories, mems_after);

    // Reusing the SAME event_id with a DIFFERENT payload -> refused, zero writes.
    let mut conflict_payload = payload.clone();
    conflict_payload["facts"][0]["content"] = json!("Tampered amount $9,999");
    let conflict_batch =
        mnemo_engine::parse_commit_batch_json(&conflict_payload, None, "cli").unwrap();
    let err = db.commit_deltas(conflict_batch).unwrap_err();
    assert!(
        err.to_string().contains("different payload"),
        "expected conflicting payload error, got: {err}"
    );
    assert_eq!(db.snapshots().len(), snaps_after);
    assert_eq!(db.stats().unwrap().memories, mems_after);

    // RB-027.1 parity: repeating identical confirmed keyed fact WITHOUT event_id
    // stays Unchanged and preserves historical `_mnemo.confirmed_at`.
    let repeat_no_evt = json!({
        "facts": [{
            "key": "tax.2026.fed",
            "content": "Paid Q4 federal estimated tax $4,200",
            "vector": [1.0, 0.0, 0.0, 0.0],
            "refs": ["file:ledger/2026-q4.md"],
            "links": ["tax.2026.state"],
            "confirm": true,
            "confirmed_by": "cpa-alice",
            "as_of": "2026-12-01",
            "review_by": "2027-04-15",
            "expires": "365d",
            "visibility": "team",
            "pinned": true,
            "pin_scope": "always"
        }]
    });
    let r_batch = mnemo_engine::parse_commit_batch_json(&repeat_no_evt, None, "cli").unwrap();
    let r_rep = db.commit_deltas(r_batch).unwrap();
    assert_eq!(r_rep.facts_added, 0);
    assert_eq!(r_rep.facts_superseded, 0);
    assert_eq!(r_rep.facts_unchanged, 1);
    let fed2 = db
        .history("tax.2026.fed", None)
        .unwrap()
        .into_iter()
        .next()
        .expect("live fed2");
    assert_eq!(
        fed2.metadata
            .get(MNEMO_META_CONFIRMED_AT)
            .and_then(Value::as_i64),
        Some(confirmed_at_1)
    );

    // WhyReport surfaces event_id, commit_message, and visible sibling keys ONLY
    // (private sibling `tax.2026.private_note` MUST NOT leak!).
    let why = db.why(&WhyOptions::new("file:ledger/2026-q4.md")).unwrap();
    assert_eq!(why.status, "known");
    let fed_entry = why
        .facts
        .iter()
        .find(|e| e.key.as_deref() == Some("tax.2026.fed"))
        .expect("fed in why");
    assert_eq!(fed_entry.event_id.as_deref(), Some("evt-2026-q4"));
    assert_eq!(
        fed_entry.commit_message.as_deref(),
        Some("Record Q4 federal + state estimated tax")
    );
    assert_eq!(fed_entry.coupled_keys, vec!["tax.2026.state".to_string()]);
    let (rendered, _) = why.render_text(6144);
    assert!(rendered.contains("event=evt-2026-q4"), "{rendered}");
    assert!(rendered.contains("coupled: tax.2026.state"), "{rendered}");
    assert!(
        !rendered.contains("tax.2026.private_note"),
        "private sibling leaked into why: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// 2. CLI `mnemo commit`, `mnemo history`, `mnemo why` + MCP `commit_deltas`
// ---------------------------------------------------------------------------

#[test]
fn cli_commit_dry_run_stdin_replay_history_why_and_mcp_roundtrip() {
    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("accounts")).unwrap();
    std::fs::write(
        dir.path().join("accounts/summary.md"),
        "Q4 account summary\n",
    )
    .unwrap();
    let brain = dir.path().join("cli.mnemo");
    {
        let mut db = Mnemo::create(&brain, "pw123", fast_cfg(4)).unwrap();
        db.flush().unwrap();
    }

    let batch_json = json!({
        "facts": [
            {
                "key": "acct.checking",
                "content": "Checking balance $12,500 after Q4 transfer",
                "vector": [1.0, 0.0, 0.0, 0.0],
                "refs": ["file:accounts/summary.md"],
                "confirm": true,
                "confirmed_by": "owner"
            },
            {
                "key": "acct.savings",
                "content": "Savings balance $40,000 after Q4 transfer",
                "vector": [0.0, 1.0, 0.0, 0.0],
                "refs": ["file:accounts/summary.md"],
                "confirm": true,
                "confirmed_by": "owner"
            },
            {
                "key": "acct.private_pin",
                "content": "Private note excluded from default visibility",
                "vector": [0.0, 0.0, 1.0, 0.0],
                "visibility": "private"
            }
        ]
    });
    let batch_file = dir.path().join("batch.json");
    std::fs::write(
        &batch_file,
        serde_json::to_string_pretty(&batch_json).unwrap(),
    )
    .unwrap();
    let size_before = std::fs::metadata(&brain).unwrap().len();

    // 1) --dry-run via file: exit 0, zero disk change.
    let dry = Command::new(mnemo_bin())
        .args([
            "commit",
            brain.to_str().unwrap(),
            "--from-json",
            batch_file.to_str().unwrap(),
            "--dry-run",
            "--event-id",
            "transfer-01",
            "--message",
            "Q4 savings transfer",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_val: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_val["dry_run"], json!(true));
    assert_eq!(dry_val["facts_added"], json!(3));
    assert_eq!(std::fs::metadata(&brain).unwrap().len(), size_before);

    // 2) Live commit via stdin (`--from-json -`).
    let mut child = Command::new(mnemo_bin())
        .args([
            "commit",
            brain.to_str().unwrap(),
            "--from-json",
            "-",
            "--event-id",
            "transfer-01",
            "--message",
            "Q4 savings transfer",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(serde_json::to_string(&batch_json).unwrap().as_bytes())
        .unwrap();
    let live = child.wait_with_output().unwrap();
    assert!(
        live.status.success(),
        "live commit failed: {}",
        String::from_utf8_lossy(&live.stderr)
    );
    let live_val: Value = serde_json::from_slice(&live.stdout).unwrap();
    assert_eq!(live_val["facts_added"], json!(3));
    assert_eq!(live_val["already_applied"], json!(false));
    assert!(live_val["txn_id"].as_u64().is_some());

    // 3) Replay same event_id & payload -> exit 0, already_applied=true.
    let replay = Command::new(mnemo_bin())
        .args([
            "commit",
            brain.to_str().unwrap(),
            "--from-json",
            batch_file.to_str().unwrap(),
            "--event-id",
            "transfer-01",
            "--message",
            "Q4 savings transfer",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(replay.status.success());
    let rep_val: Value = serde_json::from_slice(&replay.stdout).unwrap();
    assert_eq!(rep_val["already_applied"], json!(true));
    assert_eq!(rep_val["facts_added"], json!(0));

    // 4) Reuse same event_id with modified message -> non-zero exit (refused).
    let conflict = Command::new(mnemo_bin())
        .args([
            "commit",
            brain.to_str().unwrap(),
            "--from-json",
            batch_file.to_str().unwrap(),
            "--event-id",
            "transfer-01",
            "--message",
            "DIFFERENT MESSAGE",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("different payload"));

    // 5) `mnemo history` (table + json) surfaces event_id, commit_message, and
    //    visible coupled_keys while hiding `acct.private_pin` by default.
    let hist_tbl = Command::new(mnemo_bin())
        .args([
            "history",
            brain.to_str().unwrap(),
            "--key",
            "acct.checking",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(hist_tbl.status.success());
    let tbl_s = String::from_utf8(hist_tbl.stdout).unwrap();
    assert!(tbl_s.contains("event=transfer-01"), "{tbl_s}");
    assert!(tbl_s.contains("Q4 savings transfer"), "{tbl_s}");
    assert!(tbl_s.contains("coupled=[acct.savings]"), "{tbl_s}");
    assert!(!tbl_s.contains("acct.private_pin"), "{tbl_s}");

    let hist_json = Command::new(mnemo_bin())
        .args([
            "history",
            brain.to_str().unwrap(),
            "--key",
            "acct.checking",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(hist_json.status.success());
    let hj: Value = serde_json::from_slice(&hist_json.stdout).unwrap();
    assert_eq!(hj["chain"][0]["event_id"], json!("transfer-01"));
    assert_eq!(
        hj["chain"][0]["commit_message"],
        json!("Q4 savings transfer")
    );
    assert_eq!(hj["chain"][0]["coupled_keys"], json!(["acct.savings"]));

    // Explicitly passing --visibility all reveals the private sibling too.
    let hist_all = Command::new(mnemo_bin())
        .args([
            "history",
            brain.to_str().unwrap(),
            "--key",
            "acct.checking",
            "--visibility",
            "all",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .output()
        .unwrap();
    assert!(hist_all.status.success());
    let ha: Value = serde_json::from_slice(&hist_all.stdout).unwrap();
    assert_eq!(
        ha["chain"][0]["coupled_keys"],
        json!(["acct.private_pin", "acct.savings"])
    );

    // 6) `mnemo why` (text & json) surfaces event_id, commit_message, coupled_keys
    //    and never leaks private sibling.
    let why_json = Command::new(mnemo_bin())
        .args([
            "why",
            brain.to_str().unwrap(),
            "file:accounts/summary.md",
            "--format",
            "json",
            "--passphrase",
            "pw123",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(why_json.status.success());
    let wj: Value = serde_json::from_slice(&why_json.stdout).unwrap();
    let chk = wj["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == json!("acct.checking"))
        .expect("acct.checking in why");
    assert_eq!(chk["event_id"], json!("transfer-01"));
    assert_eq!(chk["commit_message"], json!("Q4 savings transfer"));
    assert_eq!(chk["coupled_keys"], json!(["acct.savings"]));

    // 7) MCP `commit_deltas` round-trip over stdio JSON-RPC (omitted memory_type
    //    defaults to semantic; confirm=true; event_id replay idempotency).
    let mut srv = Command::new(mnemo_bin())
        .args(["serve", brain.to_str().unwrap(), "--mcp"])
        .env("MNEMO_PASSPHRASE", "pw123")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = srv.stdin.take().unwrap();
    let mut stdout = BufReader::new(srv.stdout.take().unwrap());
    let mut rpc = |req: Value| -> Value {
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let _ = rpc(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"}
        }
    }));
    let mcp_args = json!({
        "event_id": "mcp-evt-1",
        "commit_message": "MCP atomic commit",
        "facts": [{
            "key": "mcp.k1",
            "content": "MCP committed fact",
            "vector": [0.0, 0.0, 0.0, 1.0],
            "confirm": true,
            "confirmed_by": "agent-mcp",
            "refs": ["file:mcp/test.rs"]
        }]
    });
    let r1 = rpc(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": { "name": "commit_deltas", "arguments": mcp_args }
    }));
    assert!(r1.get("error").is_none(), "mcp commit_deltas err: {r1}");
    let body1: Value =
        serde_json::from_str(r1["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body1["facts_added"], json!(1));
    assert_eq!(body1["already_applied"], json!(false));

    // Replay same MCP commit_deltas -> already_applied: true.
    let r2 = rpc(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": { "name": "commit_deltas", "arguments": mcp_args }
    }));
    let body2: Value =
        serde_json::from_str(r2["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body2["already_applied"], json!(true));
    assert_eq!(body2["facts_added"], json!(0));

    drop(stdin);
    let _ = srv.wait();
}

// ---------------------------------------------------------------------------
// 3. Zero-preamble hook (`--budget 0`) & onboard (`--no-start-hook`)
// ---------------------------------------------------------------------------

#[test]
fn hook_session_start_budget_zero_short_circuits_without_opening_brain() {
    // Run in an empty temp dir with NO git repo, NO .mnemo file, and NO keystore.
    let dir = tempdir().unwrap();

    // Antigravity MUST print `{}` and exit 0 so its hook protocol succeeds.
    let agy = Command::new(mnemo_bin())
        .args([
            "hook",
            "session-start",
            "--client",
            "antigravity",
            "--budget",
            "0",
        ])
        .current_dir(dir.path())
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(agy.status.success());
    assert_eq!(String::from_utf8(agy.stdout).unwrap().trim(), "{}");

    // Claude Code, Cursor, Codex, and Devin MUST print empty stdout and exit 0.
    for client in ["claude-code", "cursor", "codex", "devin"] {
        let out = Command::new(mnemo_bin())
            .args(["hook", "session-start", "--client", client, "--budget", "0"])
            .current_dir(dir.path())
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(out.status.success(), "{client} failed");
        assert!(
            out.stdout.is_empty(),
            "{client} expected empty stdout for --budget 0, got: {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

fn init_temp_git_repo(root: &Path) {
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(root)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git init failed");
}

#[test]
fn onboard_no_start_hook_persists_re_enables_and_undoes_across_all_editors() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let home = dir.path().join("home");
    let keystore = dir.path().join("store");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&keystore).unwrap();
    init_temp_git_repo(&repo);

    let run_onboard = |extra: &[&str]| {
        let out = Command::new(mnemo_bin())
            .args([
                "onboard",
                "--yes",
                "--no-model",
                "--scope",
                "project",
                "--client",
                "claude-code,cursor,antigravity,codex,devin,vscode,gemini-cli",
            ])
            .args(extra)
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MNEMO_DEV_KEYSTORE", &keystore)
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "onboard {extra:?} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 1) Onboard with --no-start-hook: SessionStart omitted on all 5 hook-capable
    //    editors while MCP + passive capture + guardrails remain wired; VS Code &
    //    Gemini CLI remain a clean no-op with MCP wired.
    run_onboard(&["--no-start-hook"]);

    let claude: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert!(claude["hooks"].get("SessionStart").is_none());
    assert!(claude["hooks"].get("SessionEnd").is_some());
    assert!(claude["hooks"].get("PreCompact").is_some());
    assert!(claude["hooks"].get("PreToolUse").is_some());

    let cursor: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    assert!(cursor["hooks"].get("sessionStart").is_none());
    assert!(cursor["hooks"].get("sessionEnd").is_some());
    assert!(cursor["hooks"].get("preToolUse").is_some());

    let agy: Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join(".agents/plugins/mnemo/hooks.json")).unwrap(),
    )
    .unwrap();
    assert!(agy["mnemo"].get("SessionStart").is_none());
    assert!(agy["mnemo"].get("PreInvocation").is_some());
    assert!(agy["mnemo"].get("Stop").is_some());

    let codex: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".codex/hooks.json")).unwrap())
            .unwrap();
    assert!(codex.get("SessionStart").is_none());
    assert!(codex.get("PreCompact").is_some());
    assert!(codex.get("PreToolUse").is_some());

    let devin: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".devin/hooks.v1.json")).unwrap())
            .unwrap();
    assert!(devin.get("SessionStart").is_none());
    assert!(devin.get("SessionEnd").is_some());
    assert!(devin.get("PreToolUse").is_some());

    // MCP-only editors wired cleanly (no-op for --no-start-hook).
    assert!(repo.join(".vscode/mcp.json").is_file());
    assert!(repo.join(".gemini/settings.json").is_file());

    // 2) Bare re-run MUST preserve --no-start-hook across all 5 hook-capable editors!
    run_onboard(&[]);
    let claude2: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert!(claude2["hooks"].get("SessionStart").is_none());
    let agy2: Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join(".agents/plugins/mnemo/hooks.json")).unwrap(),
    )
    .unwrap();
    assert!(agy2["mnemo"].get("SessionStart").is_none());
    let codex2: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".codex/hooks.json")).unwrap())
            .unwrap();
    assert!(codex2.get("SessionStart").is_none());

    // 3) --start-hook re-enables SessionStart across all 5 hook-capable editors!
    run_onboard(&["--start-hook"]);
    let claude3: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert!(claude3["hooks"].get("SessionStart").is_some());
    let cursor3: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    assert!(cursor3["hooks"].get("sessionStart").is_some());
    let agy3: Value = serde_json::from_str(
        &std::fs::read_to_string(repo.join(".agents/plugins/mnemo/hooks.json")).unwrap(),
    )
    .unwrap();
    assert!(agy3["mnemo"].get("SessionStart").is_some());
    let codex3: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".codex/hooks.json")).unwrap())
            .unwrap();
    assert!(codex3.get("SessionStart").is_some());
    let devin3: Value =
        serde_json::from_str(&std::fs::read_to_string(repo.join(".devin/hooks.v1.json")).unwrap())
            .unwrap();
    assert!(devin3.get("SessionStart").is_some());

    // 4) Switch back to --no-start-hook and verify --undo cleans everything up.
    run_onboard(&["--no-start-hook"]);
    run_onboard(&["--undo"]);
    assert!(!repo.join(".claude/settings.json").exists());
    assert!(!repo.join(".cursor/hooks.json").exists());
    assert!(!repo.join(".agents/plugins/mnemo/hooks.json").exists());
    assert!(!repo.join(".codex/hooks.json").exists());
    assert!(!repo.join(".devin/hooks.v1.json").exists());
}
