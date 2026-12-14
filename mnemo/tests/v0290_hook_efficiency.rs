//! v0.29.0 PR 2 (`v0290-2`): integration tests for per-turn hook efficiency —
//! strict closed-allowlist `is_trivial_ack` (suppressing ONLY attached-brain
//! auto-recall while preserving coordination notices, consolidation nudges,
//! substantive short queries, and Antigravity `{}` empty-hook contract) and
//! session-start-anchored recent-fact suppression (`MNEMO_RECENT_FACT_WINDOW_SECS`)
//! that NEVER hides pre-session handover facts (`spec.v0290 rev 2`, `REV-037.2`, `REV-038.2`).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use mnemo_engine::{KdfParams, Memory, MemoryType, Mnemo, MnemoConfig};
use serde_json::{json, Value};

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

struct HookHarness {
    _tmp: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
    keystore: PathBuf,
    attached: PathBuf,
}

impl HookHarness {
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

        let primary = repo.join(".git").join("mnemo").join("project.mnemo");
        std::fs::create_dir_all(primary.parent().unwrap()).unwrap();
        let attached = tmp.path().join("playbook.mnemo");

        let cfg = MnemoConfig {
            dimensions: 4,
            kdf: KdfParams::fast(),
            ..MnemoConfig::default()
        };
        let mut p = Mnemo::create(&primary, "pw-hook-290", cfg).unwrap();
        p.flush().unwrap();
        drop(p);

        let mut a = Mnemo::create(&attached, "pw-hook-290", cfg).unwrap();
        a.flush().unwrap();
        drop(a);

        Self {
            _tmp: tmp,
            repo,
            home,
            keystore,
            attached,
        }
    }

    fn run_hook(&self, args: &[&str], envs: &[(&str, &str)], stdin_json: &Value) -> Output {
        let mut cmd = Command::new(mnemo_bin());
        cmd.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("MNEMO_DEV_KEYSTORE", &self.keystore)
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .env("MNEMO_PASSPHRASE", "pw-hook-290")
            .env_remove("MNEMO_KEY_FILE")
            .env_remove("MNEMO_KEY")
            .env_remove("MNEMO_AGENT")
            .env_remove("MNEMO_ROLE")
            .env_remove("MNEMO_RECENT_FACT_WINDOW_SECS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            write!(stdin, "{}", serde_json::to_string(stdin_json).unwrap()).unwrap();
        }
        child.wait_with_output().unwrap()
    }
}

#[test]
fn trivial_ack_suppresses_only_attached_recall_never_notices_or_substantive_queries() {
    let h = HookHarness::new();
    let attach_arg = format!("playbook:{}:ro", h.attached.display());

    // Populate attached brain with facts matching substantive short queries AND a keyword
    // that also overlaps with an ack word ("proceed", "wash sales", "auth.rs").
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let m1 = Memory::new(
            "Proceed checklist: verify auth.rs token signature before deploying.",
            MemoryType::Procedural,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        adb.remember_keyed(m1, "rule.auth-check").unwrap();
        let m2 = Memory::new(
            "Wash sales tax rule: 30-day window applies across identical lots.",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        adb.remember_keyed(m2, "rule.wash-sales").unwrap();
        adb.flush().unwrap();
    }

    // 1. Trivial ack ("proceed!") with NO coordination notices:
    //    - Claude Code emits empty output (attached auto-recall suppressed!).
    //    - Antigravity emits exact "{}" empty-hook contract!
    let ack_payload = json!({
        "session_id": "sess-ack-1",
        "cwd": h.repo,
        "prompt": "  Proceed!! "
    });
    let cc_ack = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[],
        &ack_payload,
    );
    assert!(cc_ack.status.success());
    let cc_ack_out = String::from_utf8_lossy(&cc_ack.stdout);
    assert!(
        !cc_ack_out.contains("Attached brains"),
        "trivial ack must suppress attached auto-recall: {cc_ack_out}"
    );
    assert!(cc_ack_out.trim().is_empty());

    let agy_ack = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "antigravity",
            "--attach",
            &attach_arg,
        ],
        &[],
        &json!({
            "conversationId": "conv-ack-1",
            "invocationNum": 1,
            "workspaceRoot": h.repo,
            "lastUserInput": "LGTM!"
        }),
    );
    assert!(agy_ack.status.success());
    assert_eq!(
        String::from_utf8_lossy(&agy_ack.stdout).trim(),
        "{}",
        "Antigravity empty hook must preserve exact '{{}}' contract"
    );

    // 2. Substantive short queries ("fix auth.rs", "wash sales", "yes, fix auth.rs")
    //    MUST NOT be suppressed — they still receive attached auto-recall!
    for prompt in ["fix auth.rs", "wash sales", "yes, fix auth.rs"] {
        let out = h.run_hook(
            &[
                "hook",
                "user-prompt",
                "--client",
                "claude-code",
                "--attach",
                &attach_arg,
            ],
            &[],
            &json!({
                "session_id": "sess-ack-1",
                "cwd": h.repo,
                "prompt": prompt
            }),
        );
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("## Attached brains"),
            "substantive short query {prompt:?} MUST still trigger attached auto-recall: {stdout}"
        );
    }

    // 3. Trivial ack WITH an unread coordination message MUST still deliver the notice
    //    while still suppressing attached auto-recall!
    let post_out = Command::new(mnemo_bin())
        .args([
            "post",
            "worker-a",
            "--as",
            "planner-a",
            "--role",
            "planner",
            "READ: v0290-next",
        ])
        .current_dir(&h.repo)
        .env("HOME", &h.home)
        .env("MNEMO_DEV_KEYSTORE", &h.keystore)
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .env("MNEMO_PASSPHRASE", "pw-hook-290")
        .output()
        .unwrap();
    assert!(
        post_out.status.success(),
        "mnemo post failed: {}",
        String::from_utf8_lossy(&post_out.stderr)
    );
    let cc_ack_notice = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a"), ("MNEMO_ROLE", "worker")],
        &json!({
            "session_id": "sess-ack-notice",
            "cwd": h.repo,
            "prompt": "ok"
        }),
    );
    assert!(cc_ack_notice.status.success());
    let notice_out = String::from_utf8_lossy(&cc_ack_notice.stdout);
    assert!(
        notice_out.contains("READ: v0290-next"),
        "trivial ack MUST NEVER suppress coordination notices: {notice_out}"
    );
    assert!(
        !notice_out.contains("## Attached brains"),
        "trivial ack must still suppress attached auto-recall even when notice fires: {notice_out}"
    );
}

#[test]
fn session_start_anchored_suppression_preserves_pre_session_handover_facts() {
    let h = HookHarness::new();
    let attach_arg = format!("playbook:{}:ro", h.attached.display());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    // 1. Write a pre-session handover fact dated 30s BEFORE SessionStart!
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut handover = Memory::new(
            "Handover zebra_canary_290: pre-session handover note from previous session.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        handover.created_at = now - 30;
        handover.agent_id = "worker-a".into();
        adb.remember(handover).unwrap();
        adb.flush().unwrap();
    }

    // 2. Run SessionStart for `sess-handover-290` (records `session_started_at = now` in sidecar).
    let start_out = h.run_hook(
        &[
            "hook",
            "session-start",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a")],
        &json!({
            "session_id": "sess-handover-290",
            "cwd": h.repo
        }),
    );
    assert!(start_out.status.success());

    // 3. After SessionStart, write two in-session facts into the attached brain:
    //    - `in_sess_sid`: explicitly tagged with `session_id = "sess-handover-290"`
    //    - `post_start`: `session_id = None`, `created_at = now + 2` (>= session_started_at), same agent
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut in_sess_sid = Memory::new(
            "In-session tagged zebra_canary_290: same session_id fact.",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        in_sess_sid.created_at = now - 10;
        in_sess_sid.session_id = Some("sess-handover-290".into());
        adb.remember(in_sess_sid).unwrap();

        let mut post_start = Memory::new(
            "Post-start zebra_canary_290: saved via MCP after SessionStart.",
            MemoryType::Semantic,
            vec![0.0, 0.0, 1.0, 0.0],
        );
        post_start.created_at = now + 2;
        post_start.agent_id = "worker-a".into();
        adb.remember(post_start).unwrap();
        adb.flush().unwrap();
    }

    // 4. Per-turn user-prompt with default 300s window:
    //    - Pre-session handover fact MUST be surfaced!
    //    - Both in-session facts MUST be suppressed!
    let turn_default = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a")],
        &json!({
            "session_id": "sess-handover-290",
            "cwd": h.repo,
            "prompt": "Check zebra_canary_290 details"
        }),
    );
    assert!(turn_default.status.success());
    let out_def = String::from_utf8_lossy(&turn_default.stdout);
    assert!(
        out_def.contains("pre-session handover note"),
        "pre-session handover fact MUST NEVER be suppressed: {out_def}"
    );
    assert!(
        !out_def.contains("same session_id fact"),
        "same-session_id fact must be suppressed: {out_def}"
    );
    assert!(
        !out_def.contains("saved via MCP after SessionStart"),
        "post-SessionStart recent fact must be suppressed: {out_def}"
    );

    // 5. With MNEMO_RECENT_FACT_WINDOW_SECS=0 (disabled), in-session facts ARE returned!
    let turn_disabled = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[
            ("MNEMO_AGENT", "worker-a"),
            ("MNEMO_RECENT_FACT_WINDOW_SECS", "0"),
        ],
        &json!({
            "session_id": "sess-handover-290",
            "cwd": h.repo,
            "prompt": "Check zebra_canary_290 details"
        }),
    );
    assert!(turn_disabled.status.success());
    let out_dis = String::from_utf8_lossy(&turn_disabled.stdout);
    assert!(
        out_dis.contains("saved via MCP after SessionStart")
            || out_dis.contains("same session_id fact"),
        "MNEMO_RECENT_FACT_WINDOW_SECS=0 must disable suppression: {out_dis}"
    );
}

#[test]
fn rb029_2_no_start_hook_lazy_session_anchor_preserves_turn1_and_suppresses_turn2() {
    let h = HookHarness::new();
    let attach_arg = format!("playbook:{}:ro", h.attached.display());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    // Pre-session handover fact written 30s before Turn 1 (NO SessionStart ever runs!).
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut handover = Memory::new(
            "Handover lynx_no_start_290: pre-session note written before session.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        handover.created_at = now - 30;
        handover.agent_id = "worker-a".into();
        adb.remember(handover).unwrap();
        adb.flush().unwrap();
    }

    // Turn 1 (`--no-start-hook`: never ran SessionStart):
    // - MUST surface 100% of pre-session handover facts (session_started_at = None on Turn 1).
    // - Lazily writes `hook.session-start.<hash>` for Turn 2+.
    let turn1 = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a")],
        &json!({
            "session_id": "sess-no-start-290",
            "cwd": h.repo,
            "prompt": "Check lynx_no_start_290 status"
        }),
    );
    assert!(turn1.status.success());
    let out1 = String::from_utf8_lossy(&turn1.stdout);
    assert!(
        out1.contains("pre-session note written before session"),
        "RB-029.2 Turn 1 under --no-start-hook must surface handover fact: {out1}"
    );

    // During Turn 1, agent saves a new fact via MCP (`session_id = None`, `created_at >= turn_1_now`).
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut turn1_fact = Memory::new(
            "Turn1 lynx_no_start_290: newly saved during Turn 1 via MCP.",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        turn1_fact.created_at = now + 2;
        turn1_fact.agent_id = "worker-a".into();
        adb.remember(turn1_fact).unwrap();
        adb.flush().unwrap();
    }

    // Turn 2: pre-session handover fact STILL surfaces, while Turn 1 fact IS suppressed!
    let turn2 = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a")],
        &json!({
            "session_id": "sess-no-start-290",
            "cwd": h.repo,
            "prompt": "Check lynx_no_start_290 status again"
        }),
    );
    assert!(turn2.status.success());
    let out2 = String::from_utf8_lossy(&turn2.stdout);
    assert!(
        out2.contains("pre-session note written before session"),
        "RB-029.2 Turn 2 must still preserve pre-session handover fact: {out2}"
    );
    assert!(
        !out2.contains("newly saved during Turn 1 via MCP"),
        "RB-029.2 Turn 2 must suppress fact written during Turn 1 within window: {out2}"
    );
}

#[test]
fn rb029_2_hook_budget_zero_writes_session_stamp_without_opening_brain_or_keychain() {
    let h = HookHarness::new();
    let attach_arg = format!("playbook:{}:ro", h.attached.display());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    // Pre-session handover fact dated 30s before SessionStart.
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut handover = Memory::new(
            "Handover otter_b0_290: pre-session note before budget-0 start.",
            MemoryType::Semantic,
            vec![1.0, 0.0, 0.0, 0.0],
        );
        handover.created_at = now - 30;
        handover.agent_id = "worker-a".into();
        adb.remember(handover).unwrap();
        adb.flush().unwrap();
    }

    // Run Antigravity SessionStart with `--budget 0` and NO passphrase / NO keychain
    // (proving zero brain/keychain open, while preserving exact `{}` output!).
    let mut cmd = Command::new(mnemo_bin());
    cmd.args([
        "hook",
        "session-start",
        "--client",
        "antigravity",
        "--budget",
        "0",
        "--attach",
        &attach_arg,
    ])
    .current_dir(&h.repo)
    .env("HOME", &h.home)
    .env("MNEMO_DEV_KEYSTORE", &h.keystore)
    .env("MNEMO_DEV_NO_KEYCHAIN", "1")
    .env_remove("MNEMO_PASSPHRASE")
    .env_remove("MNEMO_KEY")
    .env_remove("MNEMO_KEY_FILE")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    write!(
        child.stdin.as_mut().unwrap(),
        "{}",
        json!({
            "conversationId": "conv-b0-290",
            "workspaceRoot": h.repo
        })
    )
    .unwrap();
    let b0_out = child.wait_with_output().unwrap();
    assert!(b0_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&b0_out.stdout).trim(),
        "{}",
        "Antigravity --budget 0 must still emit exact '{{}}'"
    );

    // Write a post-start fact (`created_at >= session_started_at`).
    {
        let mut adb = Mnemo::open(&h.attached, "pw-hook-290").unwrap();
        let mut post_start = Memory::new(
            "Post-start otter_b0_290: written right after budget-0 SessionStart.",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        post_start.created_at = now + 2;
        post_start.agent_id = "worker-a".into();
        adb.remember(post_start).unwrap();
        adb.flush().unwrap();
    }

    // Turn 1 on Antigravity PreInvocation: pre-session handover surfaces, post-start suppressed!
    let turn1 = h.run_hook(
        &[
            "hook",
            "user-prompt",
            "--client",
            "antigravity",
            "--attach",
            &attach_arg,
        ],
        &[("MNEMO_AGENT", "worker-a")],
        &json!({
            "conversationId": "conv-b0-290",
            "invocationNum": 1,
            "workspaceRoot": h.repo,
            "lastUserInput": "Check otter_b0_290 details"
        }),
    );
    assert!(turn1.status.success());
    let out1 = String::from_utf8_lossy(&turn1.stdout);
    assert!(
        out1.contains("pre-session note before budget-0 start"),
        "RB-029.2 --budget 0 must preserve pre-session handover fact: {out1}"
    );
    assert!(
        !out1.contains("written right after budget-0 SessionStart"),
        "RB-029.2 --budget 0 must suppress post-start recent fact on Turn 1: {out1}"
    );
}

#[test]
fn rb029_2_attached_only_setup_anchors_recent_fact_suppression_without_primary_brain() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("no-primary-repo");
    let home = tmp.path().join("home");
    let keystore = tmp.path().join("keystore");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&keystore).unwrap();

    // Intentionally NO primary `.git/mnemo/project.mnemo` — attached brain only!
    let attached = tmp.path().join("shared_playbook.mnemo");
    let cfg = MnemoConfig {
        dimensions: 4,
        kdf: KdfParams::fast(),
        ..MnemoConfig::default()
    };
    let mut adb = Mnemo::create(&attached, "pw-hook-290", cfg).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mut handover = Memory::new(
        "Handover falcon_attached_290: pre-session playbook entry.",
        MemoryType::Semantic,
        vec![1.0, 0.0, 0.0, 0.0],
    );
    handover.created_at = now - 30;
    handover.agent_id = "worker-a".into();
    adb.remember(handover).unwrap();
    adb.flush().unwrap();
    drop(adb);

    let attach_arg = format!("playbook:{}:ro", attached.display());
    let run = |args: &[&str], payload: &Value| -> Output {
        let mut cmd = Command::new(mnemo_bin());
        cmd.args(args)
            .current_dir(&repo)
            .env("HOME", &home)
            .env("MNEMO_DEV_KEYSTORE", &keystore)
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .env("MNEMO_PASSPHRASE", "pw-hook-290")
            .env("MNEMO_AGENT", "worker-a")
            .env_remove("MNEMO_RECENT_FACT_WINDOW_SECS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        write!(
            child.stdin.as_mut().unwrap(),
            "{}",
            serde_json::to_string(payload).unwrap()
        )
        .unwrap();
        child.wait_with_output().unwrap()
    };

    // SessionStart with unbound primary + attached brain anchors sidecar on attached path.
    let start = run(
        &[
            "hook",
            "session-start",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &json!({
            "session_id": "sess-attached-only-290",
            "cwd": repo
        }),
    );
    assert!(start.status.success());

    // Write a post-start fact to the attached brain.
    {
        let mut adb = Mnemo::open(&attached, "pw-hook-290").unwrap();
        let mut post_start = Memory::new(
            "Post-start falcon_attached_290: written during attached-only session.",
            MemoryType::Semantic,
            vec![0.0, 1.0, 0.0, 0.0],
        );
        post_start.created_at = now + 2;
        post_start.agent_id = "worker-a".into();
        adb.remember(post_start).unwrap();
        adb.flush().unwrap();
    }

    // Turn 1: pre-session handover fact surfaces, post-start fact is suppressed!
    let turn1 = run(
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--attach",
            &attach_arg,
        ],
        &json!({
            "session_id": "sess-attached-only-290",
            "cwd": repo,
            "prompt": "Check falcon_attached_290 guidance"
        }),
    );
    assert!(turn1.status.success());
    let out1 = String::from_utf8_lossy(&turn1.stdout);
    assert!(
        out1.contains("pre-session playbook entry"),
        "RB-029.2 attached-only must preserve pre-session handover fact: {out1}"
    );
    assert!(
        !out1.contains("written during attached-only session"),
        "RB-029.2 attached-only must suppress post-start recent fact via attached sidecar anchor: {out1}"
    );
}
