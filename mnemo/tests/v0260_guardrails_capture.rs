//! v0.26.0 PR 3 (`v0260-3`): capture-on-finish consolidation nudges,
//! default-on two-tier PreToolUse edit guardrails across 5 editors,
//! Antigravity PreInvocation guardrails, opt-in `MNEMO_STOP_CONSOLIDATE=1`,
//! and `mnemo onboard` wiring / preservation / `--undo` parity.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use mnemo_engine::{
    ConfirmOpts, Embedder, EmbedderIdentity, Memory, MemoryType, Mnemo, ThreadTurn,
    MNEMO_META_REFS, MNEMO_META_VISIBILITY,
};
use serde_json::{json, Value};
use tempfile::TempDir;

struct DummyEmbedder;
impl Embedder for DummyEmbedder {
    fn embed(&self, texts: &[&str]) -> mnemo_engine::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|_| vec![1.0, 0.0, 0.0, 0.0]).collect())
    }
    fn identity(&self) -> EmbedderIdentity {
        EmbedderIdentity {
            name: "test-dummy-4d".into(),
            dimensions: 4,
            normalize: true,
            query_convention: String::new(),
        }
    }
}

struct Harness {
    dir: TempDir,
    repo: PathBuf,
    home: PathBuf,
    keystore: PathBuf,
    brain: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let home = dir.path().join("home");
        let keystore = dir.path().join("keystore");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&keystore).unwrap();

        let git_ok = |args: &[&str], env: &[(&str, &str)]| {
            let mut c = Command::new("git");
            c.args(args)
                .current_dir(&repo)
                .env("HOME", &home)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Test User")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test User")
                .env("GIT_COMMITTER_EMAIL", "test@example.com");
            for (k, v) in env {
                c.env(k, v);
            }
            let out = c.output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git_ok(&["init", "-q"], &[]);
        std::fs::create_dir_all(repo.join("src/auth")).unwrap();
        std::fs::write(
            repo.join("src/auth/mod.rs"),
            "pub fn auth() -> bool { true }\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/unrelated.rs"), "pub fn noop() {}\n").unwrap();
        // Backdate initial commit so subsequent writes/commits have deterministic ordering.
        let old_date = "2025-01-01T00:00:00Z";
        git_ok(&["add", "."], &[]);
        git_ok(
            &["commit", "-q", "-m", "initial"],
            &[
                ("GIT_AUTHOR_DATE", old_date),
                ("GIT_COMMITTER_DATE", old_date),
            ],
        );

        let brain = repo.join(".git/mnemo/project.mnemo");
        let h = Self {
            dir,
            repo,
            home,
            keystore,
            brain,
        };
        let init = h.mnemo(&["init", "--dimensions", "4"], &[], None);
        assert!(
            init.status.success(),
            "mnemo init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        assert!(h.brain.is_file());
        h
    }

    fn mnemo(&self, args: &[&str], extra_env: &[(&str, &str)], stdin_body: Option<&str>) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
        for (k, _) in std::env::vars_os() {
            let k = k.to_string_lossy().to_string();
            if k.starts_with("MNEMO_") || k.starts_with("CLAUDE") || k == "XDG_CONFIG_HOME" {
                c.env_remove(k);
            }
        }
        c.args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("MNEMO_DEV_KEYSTORE", &self.keystore)
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .env("MNEMO_CACHE_DIR", self.dir.path().join("cache"));
        for (k, v) in extra_env {
            c.env(k, v);
        }
        if let Some(body) = stdin_body {
            c.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = c.spawn().unwrap();
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(body.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            c.stdin(Stdio::null()).output().unwrap()
        }
    }

    fn ingest_turns(&self, thread: &str, count: usize) {
        let store = mnemo_engine::keys::DirKeyStore::new(self.keystore.clone());
        let resolved =
            match mnemo_engine::keys::resolve(&self.brain, Some(&store), Duration::from_secs(5))
                .unwrap()
            {
                mnemo_engine::keys::Resolution::Found(r) => r.secret,
                _ => panic!("expected key in dev keystore"),
            };
        let mut db = match resolved {
            mnemo_engine::keys::Secret::Passphrase(p) => Mnemo::open(&self.brain, &p).unwrap(),
            mnemo_engine::keys::Secret::Key(k) => Mnemo::open_with_key(&self.brain, &k).unwrap(),
        };
        db.set_embedder(Box::new(DummyEmbedder)).unwrap();
        let turns: Vec<ThreadTurn> = (0..count)
            .map(|i| ThreadTurn {
                turn_id: format!("t-{i}"),
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: format!("Substantive engineering turn {i} discussing auth."),
                timestamp: None,
            })
            .collect();
        db.ingest_thread(thread, &turns).unwrap();
        db.flush().unwrap();
        db.close().unwrap();
    }

    fn remember_fact(
        &self,
        text: &str,
        key: &str,
        refs: &[&str],
        confirm: bool,
        visibility: Option<&str>,
    ) {
        let store = mnemo_engine::keys::DirKeyStore::new(self.keystore.clone());
        let resolved =
            match mnemo_engine::keys::resolve(&self.brain, Some(&store), Duration::from_secs(5))
                .unwrap()
            {
                mnemo_engine::keys::Resolution::Found(r) => r.secret,
                _ => panic!("expected key in dev keystore"),
            };
        let mut db = match resolved {
            mnemo_engine::keys::Secret::Passphrase(p) => Mnemo::open(&self.brain, &p).unwrap(),
            mnemo_engine::keys::Secret::Key(k) => Mnemo::open_with_key(&self.brain, &k).unwrap(),
        };
        let mut m = Memory::new(text, MemoryType::Semantic, vec![1.0, 0.0, 0.0, 0.0]);
        if !refs.is_empty() {
            m.metadata.insert(MNEMO_META_REFS.into(), json!(refs));
        }
        if let Some(v) = visibility {
            m.metadata.insert(MNEMO_META_VISIBILITY.into(), json!(v));
        }
        let (id, _) = db.remember_keyed(m, key).unwrap();
        if confirm {
            db.confirm_memory(&id.to_string(), ConfirmOpts::default())
                .unwrap();
        }
        db.flush().unwrap();
        db.close().unwrap();
    }

    fn git_commit_at(&self, file: &str, content: &str, msg: &str, date: &str) {
        std::fs::write(self.repo.join(file), content).unwrap();
        let add = Command::new("git")
            .args(["add", file])
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(add.status.success());
        let commit = Command::new("git")
            .args(["commit", "-q", "-m", msg])
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()
            .unwrap();
        assert!(
            commit.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
    }
}

#[test]
fn task_update_ready_and_done_consolidation_nudge() {
    let h = Harness::new();

    // Add and take task 1; dirty git tree without recording a decision -> stderr nudge.
    let add = h.mnemo(
        &[
            "task",
            "add",
            "Implement auth caching",
            "--slug",
            "auth-cache",
            "--for",
            "worker",
            "--as",
            "planner-a",
            "--role",
            "planner",
        ],
        &[],
        None,
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );

    let take = h.mnemo(
        &[
            "task",
            "take",
            "auth-cache",
            "--as",
            "worker-a",
            "--role",
            "worker",
        ],
        &[],
        None,
    );
    assert!(
        take.status.success(),
        "{}",
        String::from_utf8_lossy(&take.stderr)
    );
    let token = String::from_utf8_lossy(&take.stdout)
        .split('\t')
        .nth(1)
        .unwrap()
        .to_string();

    // Make an uncommitted code edit without recording any decision.
    std::fs::write(
        h.repo.join("src/auth/mod.rs"),
        "pub fn auth() -> bool { false }\n",
    )
    .unwrap();

    let upd = h.mnemo(
        &[
            "task",
            "update",
            "auth-cache",
            "--status",
            "ready",
            "--token",
            &token,
            "--as",
            "worker-a",
            "--role",
            "worker",
        ],
        &[],
        None,
    );
    assert!(upd.status.success());
    let stdout = String::from_utf8_lossy(&upd.stdout);
    let stderr = String::from_utf8_lossy(&upd.stderr);
    assert_eq!(stdout.trim(), "auth-cache\tready");
    assert!(
        stderr.contains("without a new decision/fact recorded") && stderr.contains("auth-cache"),
        "expected 1-line stderr consolidation nudge, got stderr={stderr:?}"
    );

    // Record a decision referencing the task -> marking `done` emits NO nudge!
    h.remember_fact(
        "Use token-bucket rate limit in auth cache.",
        "decision.auth-cache",
        &["auth-cache"],
        true,
        None,
    );

    let done = h.mnemo(
        &[
            "task",
            "update",
            "auth-cache",
            "--status",
            "done",
            "--as",
            "planner-a",
            "--role",
            "planner",
        ],
        &[],
        None,
    );
    assert!(done.status.success());
    let done_stderr = String::from_utf8_lossy(&done.stderr);
    assert!(
        !done_stderr.contains("without a new decision/fact recorded"),
        "unexpected nudge after recording decision: {done_stderr:?}"
    );
}

#[test]
fn user_prompt_consolidation_advisory_and_dedupe() {
    let h = Harness::new();

    // Ingest 2 non-marker turns with threshold=2 -> first prompt nudges, second is silent.
    h.ingest_turns("claude-code:s-cons-1", 2);
    let payload = json!({
        "session_id": "s-cons-1",
        "cwd": h.repo.to_string_lossy(),
        "prompt": "next step please"
    })
    .to_string();

    let first = h.mnemo(
        &["hook", "user-prompt", "--client", "claude-code"],
        &[("MNEMO_CONSOLIDATE_TURNS", "2")],
        Some(&payload),
    );
    assert!(first.status.success());
    let v: Value = serde_json::from_slice(&first.stdout).unwrap();
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or("");
    assert!(
        ctx.contains("2 turns since last recorded decision"),
        "expected turn-based consolidation advisory, got: {ctx:?}"
    );

    // Same session + same HEAD -> strictly deduped (silent).
    let second = h.mnemo(
        &["hook", "user-prompt", "--client", "claude-code"],
        &[("MNEMO_CONSOLIDATE_TURNS", "2")],
        Some(&payload),
    );
    assert!(second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stdout).trim().is_empty(),
        "expected deduped silent output, got: {}",
        String::from_utf8_lossy(&second.stdout)
    );

    // Record a fact, then land a strictly newer commit -> nudges once for the new HEAD.
    h.remember_fact("Baseline auth fact.", "decision.base", &[], true, None);

    // Commit timestamp well in the future relative to `now` so `head_ts > last_fact_ts`.
    h.git_commit_at(
        "src/unrelated.rs",
        "pub fn noop() { let _ = 1; }\n",
        "update noop",
        "2030-01-01T00:00:00Z",
    );

    let after_commit = h.mnemo(
        &["hook", "user-prompt", "--client", "claude-code"],
        &[("MNEMO_CONSOLIDATE_TURNS", "50")],
        Some(&payload),
    );
    assert!(after_commit.status.success());
    let v2: Value = serde_json::from_slice(&after_commit.stdout).unwrap();
    let ctx2 = v2["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or("");
    assert!(
        ctx2.contains("new git commit"),
        "expected new-commit advisory after HEAD advanced, got: {ctx2:?}"
    );

    // Second run at the same new HEAD -> silent again.
    let after_commit_again = h.mnemo(
        &["hook", "user-prompt", "--client", "claude-code"],
        &[("MNEMO_CONSOLIDATE_TURNS", "50")],
        Some(&payload),
    );
    assert!(after_commit_again.status.success());
    assert!(String::from_utf8_lossy(&after_commit_again.stdout)
        .trim()
        .is_empty());
}

#[test]
fn stop_consolidate_opt_in_loop_guards_and_session_cap() {
    let h = Harness::new();
    h.ingest_turns("claude-code:s-stop-1", 3);

    let claude_payload = json!({
        "session_id": "s-stop-1",
        "cwd": h.repo.to_string_lossy(),
        "stop_hook_active": false
    })
    .to_string();

    // Default OFF: emits nothing even when turns >= threshold.
    let default_off = h.mnemo(
        &["hook", "stop", "--client", "claude-code"],
        &[("MNEMO_CONSOLIDATE_TURNS", "2")],
        Some(&claude_payload),
    );
    assert!(default_off.status.success());
    assert!(String::from_utf8_lossy(&default_off.stdout)
        .trim()
        .is_empty());

    // Loop guard: Claude Code `stop_hook_active: true` -> silent even when opt-in enabled.
    let claude_loop = json!({
        "session_id": "s-stop-1",
        "cwd": h.repo.to_string_lossy(),
        "stop_hook_active": true
    })
    .to_string();
    let guarded_claude = h.mnemo(
        &["hook", "stop", "--client", "claude-code"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&claude_loop),
    );
    assert!(guarded_claude.status.success());
    assert!(String::from_utf8_lossy(&guarded_claude.stdout)
        .trim()
        .is_empty());

    // Loop guard: Cursor `loop_count > 0` -> silent.
    let cursor_loop = json!({
        "conversation_id": "s-cursor-1",
        "workspace_roots": [h.repo.to_string_lossy()],
        "loop_count": 1
    })
    .to_string();
    let guarded_cursor = h.mnemo(
        &["hook", "stop", "--client", "cursor"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&cursor_loop),
    );
    assert!(guarded_cursor.status.success());
    assert!(String::from_utf8_lossy(&guarded_cursor.stdout)
        .trim()
        .is_empty());

    // Loop guard: Antigravity `continuationActive: true` or non-NO_TOOL_CALL -> `{}`.
    for (reason, cont) in [("NO_TOOL_CALL", true), ("MAX_TOKENS", false)] {
        let agy_loop = json!({
            "conversationId": "s-agy-1",
            "cwd": h.repo.to_string_lossy(),
            "terminationReason": reason,
            "continuationActive": cont
        })
        .to_string();
        let out = h.mnemo(
            &["hook", "stop", "--client", "antigravity"],
            &[
                ("MNEMO_STOP_CONSOLIDATE", "1"),
                ("MNEMO_CONSOLIDATE_TURNS", "2"),
            ],
            Some(&agy_loop),
        );
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    }

    // Opt-in enabled, loop guard clear -> fires ONCE for Claude Code, then silent.
    let fired = h.mnemo(
        &["hook", "stop", "--client", "claude-code"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&claude_payload),
    );
    assert!(fired.status.success());
    let v: Value = serde_json::from_slice(&fired.stdout).unwrap();
    assert_eq!(v["decision"], "block");
    assert!(v["reason"]
        .as_str()
        .unwrap_or("")
        .contains("mnemo remember"));

    let second = h.mnemo(
        &["hook", "stop", "--client", "claude-code"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&claude_payload),
    );
    assert!(second.status.success());
    assert!(String::from_utf8_lossy(&second.stdout).trim().is_empty());

    // Opt-in enabled, loop guard clear -> fires ONCE for Antigravity, then `{}`.
    let agy_ok = json!({
        "conversationId": "s-agy-2",
        "cwd": h.repo.to_string_lossy(),
        "terminationReason": "NO_TOOL_CALL",
        "continuationActive": false
    })
    .to_string();
    let agy_first = h.mnemo(
        &["hook", "stop", "--client", "antigravity"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&agy_ok),
    );
    assert!(agy_first.status.success());
    let av: Value = serde_json::from_slice(&agy_first.stdout).unwrap();
    assert_eq!(av["decision"], "continue");
    assert!(av["reason"]
        .as_str()
        .unwrap_or("")
        .contains("mnemo remember"));

    let agy_second = h.mnemo(
        &["hook", "stop", "--client", "antigravity"],
        &[
            ("MNEMO_STOP_CONSOLIDATE", "1"),
            ("MNEMO_CONSOLIDATE_TURNS", "2"),
        ],
        Some(&agy_ok),
    );
    assert!(agy_second.status.success());
    assert_eq!(String::from_utf8_lossy(&agy_second.stdout).trim(), "{}");
}

#[test]
fn pre_tool_use_five_editors_tiers_privacy_and_escape_hatch() {
    let h = Harness::new();

    // Tier 1: confirmed decision on `src/auth/mod.rs`.
    h.remember_fact(
        "Never bypass HMAC signature verification in auth.",
        "decision.auth-hmac",
        &["src/auth/mod.rs"],
        true,
        None,
    );

    // Tier 1: ancestor directory decision on `src/auth`.
    h.remember_fact(
        "All auth modules must remain constant-time.",
        "decision.auth-dir",
        &["src/auth"],
        true,
        None,
    );

    // Private memory anchored to `src/auth/mod.rs` — MUST NEVER leak!
    h.remember_fact(
        "TOP_SECRET_PRIVATE_GUARDRAIL_SHOULD_NEVER_APPEAR",
        "private.auth-secret",
        &["src/auth/mod.rs"],
        true,
        Some("private"),
    );

    // Multiple Tier 2 unconfirmed/hypothesis records anchored to `src/auth/mod.rs`
    // to verify Tier 1 priority, `<= 600` byte cap, and `+N hypotheses; run mnemo why <path>`.
    for i in 1..=6 {
        h.remember_fact(
            &format!(
                "Hypothesis {i}: maybe switch auth parser to zero-copy slices with extra padding text to consume budget."
            ),
            &format!("hyp.auth-{i}"),
            &["src/auth/mod.rs"],
            false,
            None,
        );
    }

    // 1) Claude Code PreToolUse: Tier 1 before Tier 2, <= 600B, collapse note, zero permissionDecision, zero private leak.
    let cc_payload = json!({
        "session_id": "cc-guard-1",
        "cwd": h.repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": {
            "file_path": h.repo.join("src/auth/mod.rs").to_string_lossy()
        }
    })
    .to_string();
    let cc = h.mnemo(
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &[],
        Some(&cc_payload),
    );
    assert!(cc.status.success());
    let cc_val: Value = serde_json::from_slice(&cc.stdout).unwrap();
    let cc_hso = &cc_val["hookSpecificOutput"];
    assert_eq!(cc_hso["hookEventName"], "PreToolUse");
    assert!(cc_hso.get("permissionDecision").is_none());
    assert!(cc_hso.get("updatedInput").is_none());
    assert!(cc_val.get("decision").is_none());
    let cc_ctx = cc_hso["additionalContext"].as_str().unwrap();
    assert!(
        cc_ctx.len() <= 600,
        "guardrail exceeded 600 bytes: {} bytes\n{cc_ctx}",
        cc_ctx.len()
    );
    assert!(cc_ctx.contains("[GUARDRAIL]"), "{cc_ctx}");
    assert!(cc_ctx.contains("decision.auth-hmac"), "{cc_ctx}");
    assert!(
        cc_ctx.contains("hypotheses; run mnemo why src/auth/mod.rs"),
        "expected collapsed Tier 2 overflow line, got:\n{cc_ctx}"
    );
    assert!(
        !cc_ctx.contains("TOP_SECRET_PRIVATE_GUARDRAIL_SHOULD_NEVER_APPEAR"),
        "private record leaked into PreToolUse!"
    );
    if let (Some(g_pos), Some(h_pos)) = (cc_ctx.find("[GUARDRAIL]"), cc_ctx.find("[HEADS-UP]")) {
        assert!(g_pos < h_pos, "Tier 1 must appear before Tier 2");
    }

    // 2) Dedupe: second call for same (session, path) is silent.
    let cc_dup = h.mnemo(
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &[],
        Some(&cc_payload),
    );
    assert!(cc_dup.status.success());
    assert!(String::from_utf8_lossy(&cc_dup.stdout).trim().is_empty());

    // 3) Unanchored path -> silent exit 0 (served by sidecar ref-cache).
    let unanchored = json!({
        "session_id": "cc-guard-1",
        "cwd": h.repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": h.repo.join("src/unrelated.rs").to_string_lossy() }
    })
    .to_string();
    let cc_miss = h.mnemo(
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &[],
        Some(&unanchored),
    );
    assert!(cc_miss.status.success());
    assert!(String::from_utf8_lossy(&cc_miss.stdout).trim().is_empty());

    // 4) Escape hatch `MNEMO_GUARDRAILS=off` suppresses even on a brand-new session.
    let off_payload = json!({
        "session_id": "cc-guard-off",
        "cwd": h.repo.to_string_lossy(),
        "tool_input": { "file_path": "src/auth/mod.rs" }
    })
    .to_string();
    let cc_off = h.mnemo(
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &[("MNEMO_GUARDRAILS", "off")],
        Some(&off_payload),
    );
    assert!(cc_off.status.success());
    assert!(String::from_utf8_lossy(&cc_off.stdout).trim().is_empty());

    // 5) Cursor preToolUse: `{"additional_context": "..."}` and NO `permission`.
    let cur_payload = json!({
        "conversation_id": "cur-guard-1",
        "workspace_roots": [h.repo.to_string_lossy()],
        "tool_input": { "file_path": "src/auth/mod.rs" }
    })
    .to_string();
    let cur = h.mnemo(
        &["hook", "pre-tool-use", "--client", "cursor"],
        &[],
        Some(&cur_payload),
    );
    assert!(cur.status.success());
    let cur_val: Value = serde_json::from_slice(&cur.stdout).unwrap();
    assert!(cur_val.get("permission").is_none());
    assert!(cur_val["additional_context"]
        .as_str()
        .unwrap()
        .contains("[GUARDRAIL]"));

    // 6) Codex PreToolUse with multi-file `apply_patch` matching ancestor dir `src/auth`.
    let codex_payload = json!({
        "session_id": "codex-guard-1",
        "cwd": h.repo.to_string_lossy(),
        "tool_name": "apply_patch",
        "tool_input": {
            "patch": "*** Begin Patch\n*** Update File: src/unrelated.rs\n@@\n+pub fn x() {}\n*** Add File: src/auth/child.rs\n+pub fn child() {}\n*** End Patch\n"
        }
    })
    .to_string();
    let codex = h.mnemo(
        &["hook", "pre-tool-use", "--client", "codex"],
        &[],
        Some(&codex_payload),
    );
    assert!(codex.status.success());
    let codex_val: Value = serde_json::from_slice(&codex.stdout).unwrap();
    assert_eq!(
        codex_val["hookSpecificOutput"]["hookEventName"],
        "PreToolUse"
    );
    assert!(codex_val["hookSpecificOutput"]
        .get("updatedInput")
        .is_none());
    assert!(codex_val["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());
    assert!(codex_val["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("decision.auth-dir"));

    // 7) Devin / Windsurf PreToolUse.
    let devin_payload = json!({
        "session_id": "devin-guard-1",
        "cwd": h.repo.to_string_lossy(),
        "tool_input": { "path": "src/auth/mod.rs" }
    })
    .to_string();
    let devin = h.mnemo(
        &["hook", "pre-tool-use", "--client", "devin"],
        &[],
        Some(&devin_payload),
    );
    assert!(devin.status.success());
    let devin_val: Value = serde_json::from_slice(&devin.stdout).unwrap();
    assert_eq!(
        devin_val["hookSpecificOutput"]["hookEventName"],
        "PreToolUse"
    );
    assert!(devin_val["hookSpecificOutput"]
        .get("permissionDecision")
        .is_none());
    assert!(devin_val["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("[GUARDRAIL]"));

    // 8) Antigravity: NEVER PreToolUse (`{}`), delivers via PreInvocation `injectSteps` (zero `decision`).
    let agy_ptu = h.mnemo(
        &["hook", "pre-tool-use", "--client", "antigravity"],
        &[],
        Some(&json!({"conversationId": "agy-1", "cwd": h.repo.to_string_lossy(), "tool_input": {"file_path": "src/auth/mod.rs"}}).to_string()),
    );
    assert!(agy_ptu.status.success());
    assert_eq!(String::from_utf8_lossy(&agy_ptu.stdout).trim(), "{}");

    let agy_pi = h.mnemo(
        &["hook", "user-prompt", "--client", "antigravity"],
        &[],
        Some(
            &json!({
                "conversationId": "agy-guard-1",
                "invocationNum": 1,
                "cwd": h.repo.to_string_lossy(),
                "lastUserInput": "Please edit `src/auth/mod.rs` to simplify token checks."
            })
            .to_string(),
        ),
    );
    assert!(agy_pi.status.success());
    let agy_val: Value = serde_json::from_slice(&agy_pi.stdout).unwrap();
    assert!(agy_val.get("decision").is_none());
    let agy_msg = agy_val["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(agy_msg.contains("[GUARDRAIL]"), "{agy_msg}");
    assert!(agy_msg.len() <= 600, "{agy_msg}");
    assert!(!agy_msg.contains("TOP_SECRET_PRIVATE_GUARDRAIL_SHOULD_NEVER_APPEAR"));
}

#[test]
fn onboard_five_editor_guardrails_wiring_preservation_and_undo() {
    let h = Harness::new();

    // 1) Fresh onboard wires PreToolUse/preToolUse on Claude Code, Cursor, Codex, Devin — NOT Antigravity.
    let ob = h.mnemo(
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
        ob.status.success(),
        "{}",
        String::from_utf8_lossy(&ob.stderr)
    );

    // Claude Code: .claude/settings.local.json
    let cc: Value = serde_json::from_str(
        &std::fs::read_to_string(h.repo.join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    let cc_ptu = cc["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(cc_ptu.len(), 1);
    assert_eq!(cc_ptu[0]["matcher"], "Edit|Write|MultiEdit|NotebookEdit");
    assert!(cc_ptu[0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("hook pre-tool-use --client claude-code"));

    // Cursor: .cursor/hooks.json (camelCase `preToolUse`)
    let cur: Value =
        serde_json::from_str(&std::fs::read_to_string(h.repo.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    let cur_ptu = cur["hooks"]["preToolUse"].as_array().unwrap();
    assert_eq!(cur_ptu.len(), 1);
    assert_eq!(cur_ptu[0]["matcher"], "Write|Edit|StrReplace|MultiEdit");
    assert!(cur_ptu[0]["command"]
        .as_str()
        .unwrap()
        .contains("hook pre-tool-use --client cursor"));

    // Codex: .codex/hooks.json
    let codex: Value =
        serde_json::from_str(&std::fs::read_to_string(h.repo.join(".codex/hooks.json")).unwrap())
            .unwrap();
    let codex_ptu = codex["PreToolUse"].as_array().unwrap();
    assert_eq!(codex_ptu.len(), 1);
    assert_eq!(codex_ptu[0]["matcher"], "apply_patch|Edit|Write");
    assert!(codex_ptu[0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("hook pre-tool-use --client codex"));

    // Devin / Windsurf: .devin/hooks.v1.json
    let devin: Value = serde_json::from_str(
        &std::fs::read_to_string(h.repo.join(".devin/hooks.v1.json")).unwrap(),
    )
    .unwrap();
    let devin_ptu = devin["PreToolUse"].as_array().unwrap();
    assert_eq!(devin_ptu.len(), 1);
    assert_eq!(
        devin_ptu[0]["matcher"],
        "edit|write|Edit|Write|str_replace.*"
    );
    assert!(devin_ptu[0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("hook pre-tool-use --client devin"));

    // Antigravity: v0.28.0 (`REV-036.2`) wires grouped `PreToolUse` on file-mutation
    // tools for opt-in `protect.read_only` hard-deny while keeping `PreInvocation`
    // for advisory edit guardrails.
    let agy_text =
        std::fs::read_to_string(h.repo.join(".agents/plugins/mnemo/hooks.json")).unwrap();
    let agy_json: Value = serde_json::from_str(&agy_text).unwrap();
    let agy_ptu = agy_json["mnemo"]["PreToolUse"].as_array().unwrap();
    assert_eq!(agy_ptu.len(), 1);
    assert_eq!(
        agy_ptu[0]["matcher"],
        "write_to_file|replace_file_content|multi_replace_file_content|edit_file|write_file|Edit|Write|MultiEdit"
    );
    assert!(agy_ptu[0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .contains("hook pre-tool-use --client antigravity"));
    assert!(agy_text.contains("PreInvocation"), "{agy_text}");

    // 2) `--no-guardrails` removes PreToolUse/preToolUse from all 5 configs.
    let no_g = h.mnemo(
        &[
            "onboard",
            "--yes",
            "--no-model",
            "--no-guardrails",
            "--client",
            "claude-code,cursor,codex,devin,antigravity",
        ],
        &[],
        None,
    );
    assert!(no_g.status.success());
    for (rel, key) in [
        (".claude/settings.local.json", "PreToolUse"),
        (".cursor/hooks.json", "preToolUse"),
        (".codex/hooks.json", "PreToolUse"),
        (".devin/hooks.v1.json", "PreToolUse"),
        (".agents/plugins/mnemo/hooks.json", "PreToolUse"),
    ] {
        let text = std::fs::read_to_string(h.repo.join(rel)).unwrap();
        assert!(!text.contains(key), "{rel} still contained {key}: {text}");
    }

    // 3) Bare re-run preserves `--no-guardrails`.
    let rerun = h.mnemo(
        &[
            "onboard",
            "--yes",
            "--no-model",
            "--client",
            "claude-code,cursor,codex,devin",
        ],
        &[],
        None,
    );
    assert!(rerun.status.success());
    for (rel, key) in [
        (".claude/settings.local.json", "PreToolUse"),
        (".cursor/hooks.json", "preToolUse"),
        (".codex/hooks.json", "PreToolUse"),
        (".devin/hooks.v1.json", "PreToolUse"),
    ] {
        let text = std::fs::read_to_string(h.repo.join(rel)).unwrap();
        assert!(
            !text.contains(key),
            "bare re-run should preserve --no-guardrails in {rel}: {text}"
        );
    }

    // 4) `--guardrails` restores them.
    let restore = h.mnemo(
        &[
            "onboard",
            "--yes",
            "--no-model",
            "--guardrails",
            "--client",
            "claude-code,cursor,codex,devin",
        ],
        &[],
        None,
    );
    assert!(restore.status.success());
    for (rel, key) in [
        (".claude/settings.local.json", "PreToolUse"),
        (".cursor/hooks.json", "preToolUse"),
        (".codex/hooks.json", "PreToolUse"),
        (".devin/hooks.v1.json", "PreToolUse"),
    ] {
        let text = std::fs::read_to_string(h.repo.join(rel)).unwrap();
        assert!(
            text.contains(key),
            "--guardrails should restore {key} in {rel}: {text}"
        );
    }

    // 5) `--undo` removes every wired hook cleanly.
    let undo = h.mnemo(
        &[
            "onboard",
            "--yes",
            "--no-model",
            "--undo",
            "--client",
            "claude-code,cursor,codex,devin,antigravity",
        ],
        &[],
        None,
    );
    assert!(
        undo.status.success(),
        "{}",
        String::from_utf8_lossy(&undo.stderr)
    );
    for rel in [
        ".claude/settings.local.json",
        ".cursor/hooks.json",
        ".codex/hooks.json",
        ".devin/hooks.v1.json",
        ".agents/plugins/mnemo/hooks.json",
    ] {
        assert!(!h.repo.join(rel).exists(), "--undo should remove {rel}");
    }
}

#[test]
fn drifted_confirmed_fact_stays_tier1_and_turns_trigger_task_update_nudge() {
    let h = Harness::new();

    // Confirmed fact on `src/auth/mod.rs`, then modify the file on disk so it drifts!
    h.remember_fact(
        "Keep token parser allocation-free.",
        "decision.auth-alloc",
        &["src/auth/mod.rs"],
        true,
        None,
    );
    // Commit a change strictly later so git-drift detection marks `src/auth/mod.rs` drifted.
    h.git_commit_at(
        "src/auth/mod.rs",
        "pub fn auth() -> bool { /* drifted */ true }\n",
        "drift auth",
        "2030-01-01T00:00:00Z",
    );

    let payload = json!({
        "session_id": "cc-drift-1",
        "cwd": h.repo.to_string_lossy(),
        "tool_name": "Edit",
        "tool_input": { "file_path": "src/auth/mod.rs" }
    })
    .to_string();
    let out = h.mnemo(
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &[],
        Some(&payload),
    );
    assert!(out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        ctx.contains("[GUARDRAIL] [Stale | drifted]") && ctx.contains("decision.auth-alloc"),
        "expected drifted confirmed fact in Tier 1, got:\n{ctx}"
    );

    // Clean git tree + non-marker turns ingested after task start -> task update ready emits stderr nudge.
    let add = h.mnemo(
        &[
            "task",
            "add",
            "Investigate latency",
            "--slug",
            "lat-check",
            "--for",
            "worker",
            "--as",
            "planner-a",
            "--role",
            "planner",
        ],
        &[],
        None,
    );
    assert!(add.status.success());
    let take = h.mnemo(
        &[
            "task",
            "take",
            "lat-check",
            "--as",
            "worker-a",
            "--role",
            "worker",
        ],
        &[],
        None,
    );
    assert!(take.status.success());
    let token = String::from_utf8_lossy(&take.stdout)
        .split('\t')
        .nth(1)
        .unwrap()
        .to_string();

    h.ingest_turns("claude-code:lat-turn-1", 1);

    let upd = h.mnemo(
        &[
            "task",
            "update",
            "lat-check",
            "--status",
            "ready",
            "--token",
            &token,
            "--as",
            "worker-a",
            "--role",
            "worker",
        ],
        &[],
        None,
    );
    assert!(upd.status.success());
    assert_eq!(
        String::from_utf8_lossy(&upd.stdout).trim(),
        "lat-check\tready"
    );
    let stderr = String::from_utf8_lossy(&upd.stderr);
    assert!(
        stderr.contains("without a new decision/fact recorded") && stderr.contains("lat-check"),
        "expected turns-triggered stderr nudge, got: {stderr:?}"
    );
}
