//! v0.30.0 PR 2 (`v0300-2`, `REV-041.3`, `REV-042.2`): integration tests for
//! deterministic zero-API-key negative memory (`dead_end.*`) and explicit user
//! correction (`lesson.*`) auto-staging in hooks, strict false-positive & TDD
//! safety guards, per-session cap of 5, confirmation preservation, opt-out
//! controls (`MNEMO_AUTO_STAGE=off`, `mnemo onboard --no-auto-stage`),
//! privacy/ignore enforcement, and immediate `GUARDRAIL_REFS_NOTE` cache
//! invalidation.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use mnemo_engine::{
    KdfParams, Memory, Mnemo, MnemoConfig, PolicyMode, PrivacyPolicy, MNEMO_META_CONFIRMED_AT,
    MNEMO_META_EPISTEMIC, MNEMO_META_KEY, MNEMO_META_REFS,
};
use serde_json::{json, Value};

const PASS: &str = "v0300-auto-stage-test-passphrase";

const FAKE_EMBED_PY: &str = r#"
import sys, json
DIMS = 384
for line in sys.stdin:
    s = json.loads(line)
    axis = sum(bytearray(s.encode("utf-8"))) % DIMS
    v = [0.0] * DIMS
    v[axis] = 1.0
    print(json.dumps(v), flush=True)
"#;

fn python_cmd() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn write_fake_embedder(dir: &Path) -> String {
    let script = dir.join("fake_embed_384.py");
    std::fs::write(&script, FAKE_EMBED_PY).unwrap();
    let script_str = script.to_string_lossy().replace('\\', "/");
    format!("{} \"{script_str}\"", python_cmd())
}

fn mnemo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

fn create_brain(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let cfg = MnemoConfig {
        dimensions: 384,
        kdf: KdfParams::fast(),
        ..Default::default()
    };
    let mut db = Mnemo::create(path, PASS, cfg).unwrap();
    db.remember(Memory::scaffold_manifest(384)).unwrap();
    db.flush().unwrap();
    db.close().unwrap();
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    let st = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(st.success(), "git init failed in {}", dir.display());
}

fn run_hook(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    stdin_json: &Value,
    embed_cmd: Option<&str>,
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(mnemo_bin());
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("MNEMO_AGENT")
        .env_remove("MNEMO_ROLE")
        .env_remove("MNEMO_AUTO_STAGE")
        .env_remove("MNEMO_GUARDRAILS")
        .env_remove("CLAUDE_PROJECT_DIR")
        .env_remove("MNEMO_ATTACH")
        .env_remove("MNEMO_DEV_HOOK_EMBED_CMD")
        .env_remove("MNEMO_DEV_HOOK_EMBED_NAME");
    if let Some(ec) = embed_cmd {
        cmd.env("MNEMO_DEV_HOOK_EMBED_CMD", ec);
        cmd.env("MNEMO_DEV_HOOK_EMBED_NAME", "fake-384");
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn mnemo hook");
    {
        let stdin = child.stdin.as_mut().unwrap();
        let bytes = serde_json::to_vec(stdin_json).unwrap();
        stdin.write_all(&bytes).unwrap();
    }
    child.wait_with_output().expect("wait mnemo hook")
}

fn live_keyed_memories(brain: &Path) -> Vec<(String, Memory)> {
    let mut db = Mnemo::open_read_only(brain, PASS).unwrap();
    let mut out = Vec::new();
    for m in db.memories().unwrap() {
        if let Some(k) = m.metadata.get(MNEMO_META_KEY).and_then(Value::as_str) {
            if k.starts_with("lesson.") || k.starts_with("dead_end.") {
                out.push((k.to_string(), m));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn user_prompt_lesson_staging_refreshes_guardrail_cache_and_rejects_false_positives() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/pager.rs"), "pub fn read_page() {}\n").unwrap();

    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);

    let cwd_str = repo.to_string_lossy().into_owned();
    let sid = "sess-guardrail-invalidation";

    // 1. Prime `GUARDRAIL_REFS_NOTE` cache via `PreToolUse` on `src/pager.rs`
    //    while the brain has ZERO anchored refs (writes empty `v1 <stamp>`).
    let pre1 = run_hook(
        &repo,
        &home,
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "tool_name": "Edit",
            "tool_input": { "file_path": "src/pager.rs" }
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(pre1.status.success());
    assert!(
        String::from_utf8_lossy(&pre1.stdout).trim().is_empty(),
        "no guardrail expected before lesson staging"
    );

    // 2. False-positive prompts MUST NOT mutate the brain or stage anything.
    let before = std::fs::read(&brain).unwrap();
    for fp in [
        "Could you never use unwrap() in src/pager.rs?",
        "> Never use unwrap() in src/pager.rs",
        "- Never use unwrap() in src/pager.rs",
        "If we never use unwrap() in src/pager.rs, does it help",
        "Do not touch it.",
        "Never use that again",
        "Never use unwrap() in src/pager.rs\nline 2\nline 3\nline 4",
        "Remember that docs live at https://example.com/pager",
        "Never use foo\n```rust\nfn main() {}\n```",
    ] {
        let out = run_hook(
            &repo,
            &home,
            &["hook", "user-prompt", "--client", "claude-code"],
            &json!({
                "session_id": sid,
                "cwd": cwd_str,
                "prompt": fp
            }),
            Some(&embed_cmd),
            &[],
        );
        assert!(out.status.success(), "hook must always exit 0");
    }
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        before,
        "false-positive prompts must perform zero brain writes"
    );

    // 3. Cursor `postToolUse` skips prompt-time lesson staging even with matching text.
    let cursor_out = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "cursor"],
        &json!({
            "conversation_id": sid,
            "workspace_roots": [&cwd_str],
            "prompt": "Never use unwrap() in src/pager.rs"
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(cursor_out.status.success());
    assert!(live_keyed_memories(&brain).is_empty());

    // 4. Real user prompt match (solo user, NO `MNEMO_AGENT`): stages `lesson.*`
    //    as `[Hypothesis]` AND immediately refreshes `GUARDRAIL_REFS_NOTE`!
    let up = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "prompt": "Never use unwrap() in src/pager.rs"
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(up.status.success());

    let staged = live_keyed_memories(&brain);
    assert_eq!(staged.len(), 1, "expected 1 staged lesson: {staged:?}");
    let (ref key, ref mem) = staged[0];
    assert!(key.starts_with("lesson."), "{key}");
    assert_eq!(
        mem.metadata
            .get(MNEMO_META_EPISTEMIC)
            .and_then(Value::as_str),
        Some("hypothesis")
    );
    assert!(!mem.metadata.contains_key(MNEMO_META_CONFIRMED_AT));
    let refs: Vec<&str> = mem
        .metadata
        .get(MNEMO_META_REFS)
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(refs.contains(&"file:src/pager.rs"), "{refs:?}");

    // 5. CRITICAL (`REV-042.2`): The VERY NEXT `PreToolUse` on `src/pager.rs`
    //    in the SAME session MUST immediately surface `[HEADS-UP]` without
    //    stale `GUARDRAIL_REFS_NOTE` cache suppression!
    let pre2 = run_hook(
        &repo,
        &home,
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "tool_name": "Edit",
            "tool_input": { "file_path": "src/pager.rs" }
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(pre2.status.success());
    let pre2_out = String::from_utf8_lossy(&pre2.stdout);
    assert!(
        pre2_out.contains("[HEADS-UP]") && pre2_out.contains("Never use unwrap() in src/pager.rs"),
        "expected immediate [HEADS-UP] after lesson staging (GUARDRAIL_REFS_NOTE invalidation):\n{pre2_out}"
    );
}

#[test]
fn save_transcript_solo_user_stages_dead_ends_and_missed_lessons_while_tdd_safe() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/tdd.rs"), "pub fn tdd() {}\n").unwrap();
    std::fs::write(repo.join("src/broken.rs"), "pub fn broken() {}\n").unwrap();
    std::fs::write(repo.join("src/reverted.rs"), "pub fn rev() {}\n").unwrap();

    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);

    // Prime empty `GUARDRAIL_REFS_NOTE` cache on `src/broken.rs` first.
    let cwd_str = repo.to_string_lossy().into_owned();
    let sid = "sess-solo-transcript";
    let pre0 = run_hook(
        &repo,
        &home,
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "tool_name": "Edit",
            "tool_input": { "file_path": "src/broken.rs" }
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(pre0.status.success());

    // Build a Claude Code JSONL transcript with:
    //  - Normal TDD loop on `src/tdd.rs`: 3 fails then 1 pass -> MUST stage 0 dead ends!
    //  - Unresolved loop on `src/broken.rs`: 3 consecutive fails, NO pass -> stages dead_end!
    //  - Explicit `git checkout -- src/reverted.rs` -> stages dead_end!
    //  - Assistant turn with "Never use ..." -> MUST NOT stage lesson!
    //  - User turn with "Remember that WAL frames must stay 4 KiB aligned in src/broken.rs" -> stages lesson!
    let lines = vec![
        // TDD loop on src/tdd.rs (red x3 -> green)
        json!({"type":"assistant","uuid":"u1","message":{"role":"assistant","content":[{"type":"tool_use","id":"e_tdd","name":"Edit","input":{"file_path":"src/tdd.rs"}}]}}),
        json!({"type":"assistant","uuid":"u2","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_t1","name":"Bash","input":{"command":"cargo test --test tdd"}}]}}),
        json!({"type":"user","uuid":"u3","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_t1","is_error":true,"content":"test result: FAILED"}]}}),
        json!({"type":"assistant","uuid":"u4","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_t2","name":"Bash","input":{"command":"cargo test --test tdd"}}]}}),
        json!({"type":"user","uuid":"u5","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_t2","is_error":true,"content":"test result: FAILED"}]}}),
        json!({"type":"assistant","uuid":"u6","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_t3","name":"Bash","input":{"command":"cargo test --test tdd"}}]}}),
        json!({"type":"user","uuid":"u7","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_t3","is_error":true,"content":"test result: FAILED"}]}}),
        json!({"type":"assistant","uuid":"u8","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_t4","name":"Bash","input":{"command":"cargo test --test tdd"}}]}}),
        json!({"type":"user","uuid":"u9","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_t4","is_error":false,"content":"test result: ok. 1 passed"}]}}),
        // Unresolved 3x failing loop on src/broken.rs (no subsequent pass!)
        json!({"type":"assistant","uuid":"b1","message":{"role":"assistant","content":[{"type":"tool_use","id":"e_brk","name":"Edit","input":{"file_path":"src/broken.rs"}}]}}),
        json!({"type":"assistant","uuid":"b2","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_b1","name":"Bash","input":{"command":"cargo test --test broken"}}]}}),
        json!({"type":"user","uuid":"b3","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_b1","is_error":true,"content":"test result: FAILED"}]}}),
        json!({"type":"assistant","uuid":"b4","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_b2","name":"Bash","input":{"command":"cargo test --test broken"}}]}}),
        json!({"type":"user","uuid":"b5","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_b2","is_error":true,"content":"test result: FAILED"}]}}),
        json!({"type":"assistant","uuid":"b6","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_b3","name":"Bash","input":{"command":"cargo test --test broken"}}]}}),
        json!({"type":"user","uuid":"b7","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_b3","is_error":true,"content":"test result: FAILED"}]}}),
        // Explicit `git checkout -- src/reverted.rs`
        json!({"type":"assistant","uuid":"r1","message":{"role":"assistant","content":[{"type":"tool_use","id":"c_rev","name":"Bash","input":{"command":"git checkout -- src/reverted.rs"}}]}}),
        json!({"type":"user","uuid":"r2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"c_rev","is_error":false,"content":""}]}}),
        // Assistant turn with rule-like phrasing -> MUST NOT stage as lesson!
        json!({"type":"assistant","uuid":"a1","message":{"role":"assistant","content":[{"type":"text","text":"Never use unsafe blocks in src/tdd.rs"}]}}),
        // User turn with missed persistent rule -> MUST stage as lesson!
        json!({"type":"user","uuid":"m1","message":{"role":"user","content":"Remember that WAL frames must stay 4 KiB aligned in src/broken.rs"}}),
    ];
    let transcript = tmp.path().join("solo.jsonl");
    let body: String = lines
        .into_iter()
        .map(|v| serde_json::to_string(&v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&transcript, body).unwrap();

    // Run `session-end` with NO `MNEMO_AGENT` (solo user).
    let se = run_hook(
        &repo,
        &home,
        &["hook", "session-end", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "transcript_path": transcript.to_string_lossy()
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(se.status.success(), "session-end must exit 0");

    let staged = live_keyed_memories(&brain);
    let keys: Vec<&str> = staged.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        staged.len(),
        3,
        "expected exactly 3 staged items (broken dead_end, reverted dead_end, WAL lesson), got: {keys:?}"
    );
    assert!(
        !staged.iter().any(|(_, m)| m.content.contains("src/tdd.rs")),
        "TDD red->red->red->green loop and assistant turn must NEVER stage: {staged:?}"
    );
    assert!(
        staged
            .iter()
            .any(|(k, m)| k.starts_with("dead_end.") && m.content.contains("src/broken.rs")),
        "expected unresolved dead_end for src/broken.rs: {staged:?}"
    );
    assert!(
        staged.iter().any(|(k, m)| k.starts_with("dead_end.")
            && m.content.contains("git checkout -- src/reverted.rs")),
        "expected revert dead_end for src/reverted.rs: {staged:?}"
    );
    assert!(
        staged
            .iter()
            .any(|(k, m)| k.starts_with("lesson.") && m.content.contains("4 KiB aligned")),
        "expected missed user lesson: {staged:?}"
    );
    for (k, m) in &staged {
        assert_eq!(
            m.metadata.get(MNEMO_META_EPISTEMIC).and_then(Value::as_str),
            Some("hypothesis"),
            "{k} must be staged strictly as [Hypothesis]"
        );
        assert!(!m.metadata.contains_key(MNEMO_META_CONFIRMED_AT));
    }

    // Immediate `PreToolUse` on `src/broken.rs` surfaces `[HEADS-UP]` cleanly!
    let pre1 = run_hook(
        &repo,
        &home,
        &["hook", "pre-tool-use", "--client", "claude-code"],
        &json!({
            "session_id": sid,
            "cwd": cwd_str,
            "tool_name": "Edit",
            "tool_input": { "file_path": "src/broken.rs" }
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(pre1.status.success());
    let pre1_out = String::from_utf8_lossy(&pre1.stdout);
    assert!(
        pre1_out.contains("[HEADS-UP]") && pre1_out.contains("src/broken.rs"),
        "expected [HEADS-UP] on src/broken.rs after save_transcript staging:\n{pre1_out}"
    );
}

#[test]
fn per_session_cap_of_5_dedupe_and_confirmation_preservation() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);
    let cwd_str = repo.to_string_lossy().into_owned();
    let sid = "sess-cap-5";

    // Fire rule 1 twice (varying case/punctuation) -> must dedupe and NOT burn cap!
    for prompt in [
        "Never use unwrap() in storage code",
        "never use unwrap() in storage code.",
        "Always use pnpm instead of npm in workspace",
        "Do not touch Cargo.lock manually",
        "Stop suggesting mocks for store tests",
        "Remember that WAL pages stay 4 KiB aligned",
        // 6th and 7th distinct rules MUST be dropped by the 5-per-session cap!
        "Never use global mutexes in pager code",
        "Always use fsync before atomic rename",
    ] {
        let out = run_hook(
            &repo,
            &home,
            &["hook", "user-prompt", "--client", "claude-code"],
            &json!({
                "session_id": sid,
                "cwd": cwd_str,
                "prompt": prompt
            }),
            Some(&embed_cmd),
            &[],
        );
        assert!(out.status.success());
    }

    let staged = live_keyed_memories(&brain);
    assert_eq!(
        staged.len(),
        5,
        "hard per-session cap must stop strictly at 5 distinct items: {staged:?}"
    );
    assert!(
        !staged
            .iter()
            .any(|(_, m)| m.content.contains("global mutexes")),
        "6th distinct rule must not exceed session cap of 5"
    );

    // Confirm the first staged lesson via `mnemo confirm <key>`, then re-fire it
    // in a brand-new session -> MUST preserve `[Fact]` and NEVER demote!
    let first_key = staged[0].0.clone();
    let confirm = Command::new(mnemo_bin())
        .args(["confirm", &first_key])
        .current_dir(&repo)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .expect("confirm");
    assert!(
        confirm.status.success(),
        "confirm failed: {}",
        String::from_utf8_lossy(&confirm.stderr)
    );

    let after_confirm = std::fs::read(&brain).unwrap();
    let retry = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "sess-next-day",
            "cwd": cwd_str,
            "prompt": &staged[0].1.content
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(retry.status.success());
    assert_eq!(
        std::fs::read(&brain).unwrap(),
        after_confirm,
        "repeating an already-confirmed lesson must be a zero-write no-op"
    );
    let mut db = Mnemo::open_read_only(&brain, PASS).unwrap();
    let live = db.history(&first_key, None).unwrap().pop().unwrap();
    assert!(
        live.metadata.contains_key(MNEMO_META_CONFIRMED_AT),
        "hook auto-staging must NEVER demote a confirmed [Fact]"
    );
}

#[test]
fn opt_out_controls_privacy_policy_and_onboard_no_auto_stage_persistence() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let keystore = tmp.path().join("keystore");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&keystore).unwrap();
    let embed_cmd = write_fake_embedder(tmp.path());

    let repo = tmp.path().join("repo");
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("secrets")).unwrap();
    std::fs::write(repo.join(".mnemoignore"), "secrets/**\n").unwrap();
    std::fs::write(repo.join("secrets/prod.env"), "SECRET=1\n").unwrap();

    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);
    let cwd_str = repo.to_string_lossy().into_owned();

    // 1. `MNEMO_AUTO_STAGE=off` and `--no-auto-stage` flag both disable staging cleanly.
    let before = std::fs::read(&brain).unwrap();
    let off_env = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "s-optout",
            "cwd": cwd_str,
            "prompt": "Never use unwrap() in production handlers"
        }),
        Some(&embed_cmd),
        &[("MNEMO_AUTO_STAGE", "off")],
    );
    assert!(off_env.status.success());
    let off_flag = run_hook(
        &repo,
        &home,
        &[
            "hook",
            "user-prompt",
            "--client",
            "claude-code",
            "--no-auto-stage",
        ],
        &json!({
            "session_id": "s-optout",
            "cwd": cwd_str,
            "prompt": "Never use unwrap() in production handlers"
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(off_flag.status.success());
    assert_eq!(std::fs::read(&brain).unwrap(), before);

    // 2. `.mnemoignore`d-only file target is dropped silently.
    let ignored = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "s-priv",
            "cwd": cwd_str,
            "prompt": "Do not touch secrets/prod.env manually"
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(ignored.status.success());
    assert!(live_keyed_memories(&brain).is_empty());

    // 3. Default policy redacts secrets; neither `_mnemo.key`, nor the content,
    //    nor the plaintext `hook.auto-stage.*` sidecar note, nor `mnemo render --wiki`
    //    may contain the raw or hyphen-mutated secret (`RB-030.1`).
    //    Strict `Reject` policy drops secret-bearing lessons silently.
    let secret_tok = "ghp_1234567890abcdef1234567890abcdef1234";
    let redacted_out = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "s-priv",
            "cwd": cwd_str,
            "prompt": format!("Never use token {secret_tok} in staging scripts")
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(redacted_out.status.success());
    let staged = live_keyed_memories(&brain);
    assert_eq!(staged.len(), 1);
    assert!(!staged[0].1.content.contains(secret_tok));
    assert!(staged[0].1.content.contains("[redacted:"));
    let key_lower = staged[0].0.to_ascii_lowercase();
    assert!(
        !key_lower.contains("1234567890") && !key_lower.contains("ghp-"),
        "RB-030.1: raw or mutated secret leaked into _mnemo.key: {}",
        staged[0].0
    );

    // Inspect plaintext `hook.auto-stage.*` sidecar notes inside `<brain>.mnemo-shared/`.
    let sidecar_dir = {
        let mut p = brain.as_os_str().to_os_string();
        p.push(".mnemo-shared");
        std::path::PathBuf::from(p)
    };
    let mut found_auto_stage_sidecar = false;
    for entry in std::fs::read_dir(&sidecar_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("hook.auto-stage.") {
            found_auto_stage_sidecar = true;
            let raw = std::fs::read_to_string(entry.path()).unwrap();
            let raw_lower = raw.to_ascii_lowercase();
            assert!(
                !raw_lower.contains("1234567890") && !raw_lower.contains("ghp-"),
                "RB-030.1: raw or mutated secret leaked into sidecar {name}: {raw}"
            );
        }
    }
    assert!(
        found_auto_stage_sidecar,
        "expected hook.auto-stage.* sidecar note to exist in {}",
        sidecar_dir.display()
    );

    // Verify `mnemo render --wiki` never contains the secret (raw or mutated).
    let wiki_dir = repo.join("wiki_rb0301");
    let wiki_out = Command::new(mnemo_bin())
        .args(["render", brain.to_str().unwrap(), "--wiki", "wiki_rb0301"])
        .current_dir(&repo)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .expect("render --wiki");
    assert!(
        wiki_out.status.success(),
        "render --wiki failed: {}",
        String::from_utf8_lossy(&wiki_out.stderr)
    );
    for fname in mnemo_engine::WIKI_FILENAMES {
        let body = std::fs::read_to_string(wiki_dir.join(fname)).unwrap();
        let body_lower = body.to_ascii_lowercase();
        assert!(
            !body_lower.contains("1234567890") && !body_lower.contains("ghp-"),
            "RB-030.1: secret leaked into wiki {fname}:\n{body}"
        );
    }

    // 3b. Redact-mode custom pattern & PII policy MUST also recompute `_mnemo.key`
    //     after redaction so neither `_mnemo.key`, sidecar notes, nor wiki contain
    //     the raw or hyphenated custom token / SSN (`RB-030.1`).
    {
        let mut db = Mnemo::open(&brain, PASS).unwrap();
        db.set_policy(PrivacyPolicy {
            secrets: PolicyMode::Redact,
            pii: PolicyMode::Redact,
            custom_mode: PolicyMode::Redact,
            custom_patterns: vec!["ACCT-*".into()],
            ..Default::default()
        })
        .unwrap();
        db.flush().unwrap();
    }
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/billing.rs"), "pub fn bill() {}\n").unwrap();
    let custom_out = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "s-priv-redact",
            "cwd": cwd_str,
            "prompt": "Never use ACCT-987654 or SSN 123-45-6789 in src/billing.rs"
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(custom_out.status.success());
    let staged_after_custom = live_keyed_memories(&brain);
    assert_eq!(staged_after_custom.len(), 2);
    for (k, m) in &staged_after_custom {
        let kl = k.to_ascii_lowercase();
        let cl = m.content.to_ascii_lowercase();
        for forbidden in ["987654", "acct-987654", "123-45-6789", "123-45"] {
            assert!(
                !kl.contains(forbidden) && !cl.contains(forbidden),
                "RB-030.1: Redact-mode PII/custom token '{forbidden}' leaked into key='{k}' or content='{}'",
                m.content
            );
        }
    }
    for entry in std::fs::read_dir(&sidecar_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("hook.auto-stage.") {
            let raw_lower = std::fs::read_to_string(entry.path())
                .unwrap()
                .to_ascii_lowercase();
            for forbidden in ["987654", "acct-987654", "123-45-6789", "123-45"] {
                assert!(
                    !raw_lower.contains(forbidden),
                    "RB-030.1: Redact-mode PII/custom token '{forbidden}' leaked into sidecar {name}"
                );
            }
        }
    }
    let wiki_out2 = Command::new(mnemo_bin())
        .args(["render", brain.to_str().unwrap(), "--wiki", "wiki_rb0301"])
        .current_dir(&repo)
        .env("MNEMO_PASSPHRASE", PASS)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .output()
        .expect("render --wiki 2");
    assert!(wiki_out2.status.success());
    for fname in mnemo_engine::WIKI_FILENAMES {
        let body_lower = std::fs::read_to_string(wiki_dir.join(fname))
            .unwrap()
            .to_ascii_lowercase();
        for forbidden in ["987654", "acct-987654", "123-45-6789", "123-45"] {
            assert!(
                !body_lower.contains(forbidden),
                "RB-030.1: Redact-mode PII/custom token '{forbidden}' leaked into wiki {fname}"
            );
        }
    }

    {
        let mut db = Mnemo::open(&brain, PASS).unwrap();
        db.set_policy(PrivacyPolicy {
            secrets: PolicyMode::Reject,
            pii: PolicyMode::Reject,
            ..Default::default()
        })
        .unwrap();
        db.flush().unwrap();
    }
    let rejected_out = run_hook(
        &repo,
        &home,
        &["hook", "user-prompt", "--client", "claude-code"],
        &json!({
            "session_id": "s-priv2",
            "cwd": cwd_str,
            "prompt": format!("Always rotate {secret_tok} before pushing")
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(rejected_out.status.success());
    assert_eq!(
        live_keyed_memories(&brain).len(),
        2,
        "Reject-mode privacy policy must drop secret-bearing auto-stage candidate"
    );

    // 4. `mnemo onboard --no-auto-stage` persists across bare re-runs across
    //    hook-capable editors and NEVER wires a `PostToolUse` hook!
    let ob_repo = tmp.path().join("ob_repo");
    init_git_repo(&ob_repo);
    let run_onboard = |args: &[&str]| -> Output {
        Command::new(mnemo_bin())
            .args(args)
            .current_dir(&ob_repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MNEMO_DEV_KEYSTORE", &keystore)
            .env_remove("CLAUDE_PROJECT_DIR")
            .output()
            .expect("onboard")
    };
    let ob1 = run_onboard(&[
        "onboard",
        "--client",
        "claude-code,antigravity,codex,devin",
        "--no-auto-stage",
        "--no-model",
        "--yes",
    ]);
    assert!(
        ob1.status.success(),
        "onboard --no-auto-stage failed: {}",
        String::from_utf8_lossy(&ob1.stderr)
    );
    for cfg_rel in [
        ".claude/settings.local.json",
        ".agents/plugins/mnemo/hooks.json",
        ".codex/hooks.json",
        ".devin/hooks.v1.json",
    ] {
        let body = std::fs::read_to_string(ob_repo.join(cfg_rel)).unwrap();
        assert!(
            body.contains("--no-auto-stage"),
            "{cfg_rel} should persist --no-auto-stage:\n{body}"
        );
        assert!(
            !body.contains("PostToolUse"),
            "{cfg_rel} MUST NOT wire a PostToolUse hook:\n{body}"
        );
    }

    // Bare re-run MUST preserve `--no-auto-stage`.
    let ob2 = run_onboard(&[
        "onboard",
        "--client",
        "claude-code,antigravity,codex,devin",
        "--no-model",
        "--yes",
    ]);
    assert!(ob2.status.success());
    let claude_after_rerun =
        std::fs::read_to_string(ob_repo.join(".claude/settings.local.json")).unwrap();
    assert!(
        claude_after_rerun.contains("--no-auto-stage"),
        "bare onboard re-run must preserve --no-auto-stage:\n{claude_after_rerun}"
    );

    // Explicit `--auto-stage` removes `--no-auto-stage` cleanly.
    let ob3 = run_onboard(&[
        "onboard",
        "--client",
        "claude-code",
        "--auto-stage",
        "--no-model",
        "--yes",
    ]);
    assert!(ob3.status.success());
    let claude_reenabled =
        std::fs::read_to_string(ob_repo.join(".claude/settings.local.json")).unwrap();
    assert!(
        !claude_reenabled.contains("--no-auto-stage"),
        "--auto-stage must re-enable hook auto-staging:\n{claude_reenabled}"
    );
}

#[test]
fn array_shaped_claude_tool_result_failure_triggers_dead_end_detection() {
    // RB-030.3: Claude Code JSONL transcripts serialize `tool_result.content`
    // as either a string OR an array of `{"type": "text", "text": "..."}`
    // blocks. Even when `is_error` is false/omitted, array-shaped failure
    // output (`exit code 101` / `test result: FAILED`) must trigger
    // `dead_end.*` detection after 3 consecutive unresolved failures.
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    init_git_repo(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/array_fail.rs"), "pub fn f() {}\n").unwrap();

    let embed_cmd = write_fake_embedder(tmp.path());
    let brain = repo.join(".git/mnemo/project.mnemo");
    create_brain(&brain);

    let transcript = tmp.path().join("array_tool_result.jsonl");
    let mut lines = Vec::new();
    lines.push(json!({
        "uuid": "u1",
        "type": "user",
        "message": {"role": "user", "content": "Fix src/array_fail.rs"}
    }));
    lines.push(json!({
        "uuid": "a1",
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [
                {"type": "tool_use", "id": "ed1", "name": "Edit", "input": {"file_path": "src/array_fail.rs"}}
            ]
        }
    }));
    for i in 1..=3 {
        let cid = format!("cmd{i}");
        lines.push(json!({
            "uuid": format!("ac{i}"),
            "type": "assistant",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": cid, "name": "Bash", "input": {"command": "cargo test array_fail"}}
                ]
            }
        }));
        lines.push(json!({
            "uuid": format!("tr{i}"),
            "type": "user",
            "message": {
                "role": "user",
                "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": cid,
                        "is_error": false,
                        "content": [
                            {"type": "text", "text": "running 1 test"},
                            {"type": "text", "text": "test result: FAILED. 0 passed; 1 failed\nexit code 101"}
                        ]
                    }
                ]
            }
        }));
    }
    let jsonl = lines
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&transcript, format!("{jsonl}\n")).unwrap();

    let cwd_str = repo.to_str().unwrap();
    let out = run_hook(
        &repo,
        &home,
        &["hook", "session-end", "--client", "claude-code"],
        &json!({
            "session_id": "s-array-tr",
            "cwd": cwd_str,
            "transcript_path": transcript.to_str().unwrap()
        }),
        Some(&embed_cmd),
        &[],
    );
    assert!(
        out.status.success(),
        "save-transcript failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let staged = live_keyed_memories(&brain);
    assert!(
        staged.iter().any(|(k, m)| {
            k.starts_with("dead_end.")
                && m.content.contains("cargo test array_fail")
                && m.metadata.get(MNEMO_META_EPISTEMIC).and_then(Value::as_str)
                    == Some("hypothesis")
        }),
        "RB-030.3: array-shaped tool_result failure must stage dead_end.*: {staged:#?}"
    );
}
