//! v0.31.2 integration tests (`REV-048.1`, `REV-048.2`, `REV-048.3`):
//! - First-class non-git workspace support (`.mnemo/project.mnemo` fallback)
//! - Subdirectory zero-arg CLI, `detect_workspace_root`, `link --role canonical`,
//!   `render`, `policy set --preset personal-finance`, `absorb`, `onboard`,
//!   `onboard --undo`
//! - Non-git `PreToolUse` `protect.read_only` hard-deny from root and subdir
//! - Non-git MCP `roots/list` binding (root, subdir, and migrated `git init`)
//! - `$HOME/.mnemo` non-collision, `$HOME`/`/` refusal, symlink refusal
//! - Seamless Priority 1b adoption after `git init`
//! - `mnemo init --no-prompt` / `--yes` / `-y` (`REV-048.2`)

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{json, Value};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mnemo")
}

struct Harness {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    keystore: PathBuf,
    ws: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let keystore = tmp.path().join("keystore");
        let ws = tmp.path().join("workspace");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&keystore).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        Self {
            _tmp: tmp,
            home,
            keystore,
            ws,
        }
    }

    fn cmd_in(
        &self,
        dir: &Path,
        args: &[&str],
        extra_env: &[(&str, &str)],
        stdin_bytes: Option<&[u8]>,
    ) -> Output {
        let mut c = Command::new(bin());
        c.args(args)
            .current_dir(dir)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("MNEMO_DEV_KEYSTORE", &self.keystore)
            .env("MNEMO_CACHE_DIR", self._tmp.path().join("cache"))
            .env("MNEMO_MODEL_BASE_URL", "http://127.0.0.1:9")
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("MNEMO_PASSPHRASE")
            .env_remove("MNEMO_KEY")
            .env_remove("MNEMO_KEY_FILE")
            .env_remove("MNEMO_KEY_COMMAND")
            .env_remove("MNEMO_PERSONAL_BRAIN")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            c.env(k, v);
        }
        if let Some(bytes) = stdin_bytes {
            c.stdin(Stdio::piped());
            let mut child = c.spawn().unwrap();
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
            child.wait_with_output().unwrap()
        } else {
            c.stdin(Stdio::null());
            c.output().unwrap()
        }
    }

    fn mnemo(&self, args: &[&str]) -> Output {
        self.cmd_in(&self.ws, args, &[], None)
    }
}

fn path_to_file_uri(p: &Path) -> String {
    let canon = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = canon.to_string_lossy().replace('\\', "/");
    let stripped = s.strip_prefix("//?/").unwrap_or(&s);
    let encoded = stripped.replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

#[test]
fn init_no_prompt_and_yes_aliases_skip_recovery_prompt_and_print_human_step() {
    let h = Harness::new();
    for (i, flag) in ["--no-prompt", "--yes", "-y"].iter().enumerate() {
        let d = h._tmp.path().join(format!("ws-flag-{i}"));
        std::fs::create_dir_all(&d).unwrap();
        let out = h.cmd_in(&d, &["init", flag], &[], None);
        assert!(
            out.status.success(),
            "init {flag} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stdout.contains("human step: back up the recovery code with `mnemo recovery-code ")
                && stdout.contains("in a terminal of your own"),
            "flag {flag} missing human step line: stdout={stdout}"
        );
        assert!(
            !stderr.contains("doesn't look like a terminal"),
            "flag {flag} should skip show_recovery_code cleanly: stderr={stderr}"
        );
        let brain = d.join(".mnemo/project.mnemo");
        assert!(brain.is_file(), "expected brain at {}", brain.display());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(d.join(".mnemo"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "non-git .mnemo dir must be mode 0700");
        }
    }
}

#[test]
fn non_git_workspace_cli_subdir_policy_link_render_and_protect_guardrail() {
    let h = Harness::new();
    let sub = h.ws.join("nested/deep");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(h.ws.join("taxes")).unwrap();
    std::fs::create_dir_all(h.ws.join("docs")).unwrap();
    std::fs::write(h.ws.join("taxes/2025-return.pdf"), "tax data").unwrap();
    std::fs::write(h.ws.join("docs/plan.md"), "# Plan\n").unwrap();
    std::fs::write(h.ws.join(".mnemoignore"), "ignored-dir/**\n").unwrap();
    std::fs::create_dir_all(h.ws.join("ignored-dir")).unwrap();
    std::fs::write(h.ws.join("ignored-dir/secret.txt"), "skip me").unwrap();

    // 1. Pathless `mnemo init --no-prompt` creates `<ws>/.mnemo/project.mnemo`.
    let init = h.mnemo(&["init", "--no-prompt", "--dimensions", "4"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(h.ws.join(".mnemo/project.mnemo").is_file());

    // 2. Zero-arg CLI commands (including `commit --from-json -`) work from a nested subdirectory!
    let batch = serde_json::to_vec(&json!({
        "facts": [{
            "key": "fact.tax-schedule",
            "content": "Quarterly estimated tax due dates follow IRS Form 1040-ES",
            "memory_type": "semantic",
            "vector": [1.0, 0.0, 0.0, 0.0],
            "confirm": true,
            "refs": ["file:docs/plan.md"]
        }]
    }))
    .unwrap();
    let rem = h.cmd_in(&sub, &["commit", "--from-json", "-"], &[], Some(&batch));
    assert!(
        rem.status.success(),
        "commit from subdir: stdout={} stderr={}",
        String::from_utf8_lossy(&rem.stdout),
        String::from_utf8_lossy(&rem.stderr)
    );

    // `.mnemoignore` at workspace root is honored even when invoked from `nested/deep`.
    let bad_batch = serde_json::to_vec(&json!({
        "facts": [{
            "key": "fact.ignored",
            "content": "Should be blocked by root .mnemoignore",
            "memory_type": "semantic",
            "vector": [0.0, 1.0, 0.0, 0.0],
            "refs": ["file:ignored-dir/secret.txt"]
        }]
    }))
    .unwrap();
    let rem_ignored = h.cmd_in(&sub, &["commit", "--from-json", "-"], &[], Some(&bad_batch));
    assert!(
        !rem_ignored.status.success(),
        "expected root .mnemoignore to reject ref from subdir"
    );

    let about = h.cmd_in(&sub, &["about"], &[], None);
    assert!(
        about.status.success(),
        "about from subdir: {}",
        String::from_utf8_lossy(&about.stderr)
    );

    // 3. `link --role canonical` & `render` work cleanly from a subdirectory, normalizing
    //    `../../docs/plan.md` against the detected non-git workspace root!
    let link = h.cmd_in(
        &sub,
        &[
            "link",
            "../../docs/plan.md",
            "--role",
            "canonical",
            "--scope",
            "planning",
        ],
        &[],
        None,
    );
    assert!(
        link.status.success(),
        "link from subdir: {}",
        String::from_utf8_lossy(&link.stderr)
    );
    let links_list = h.cmd_in(&sub, &["link", "list"], &[], None);
    assert!(
        links_list.status.success(),
        "links from subdir: {}",
        String::from_utf8_lossy(&links_list.stderr)
    );
    let links_out = String::from_utf8_lossy(&links_list.stdout);
    assert!(
        links_out.contains("docs/plan.md"),
        "expected workspace-relative docs/plan.md in links: {links_out}"
    );

    let rendered = h.cmd_in(
        &sub,
        &["render", "--prefix", "fact.", "--format", "markdown"],
        &[],
        None,
    );
    assert!(
        rendered.status.success(),
        "render from subdir: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let render_out = String::from_utf8_lossy(&rendered.stdout);
    assert!(
        render_out.contains("fact.tax-schedule"),
        "render output: {render_out}"
    );

    // 4. `policy set --preset personal-finance` works cleanly in non-git workspace.
    let pol = h.cmd_in(
        &sub,
        &["policy", "set", "--preset", "personal-finance"],
        &[],
        None,
    );
    assert!(
        pol.status.success(),
        "policy set: {}",
        String::from_utf8_lossy(&pol.stderr)
    );

    // 5. `PreToolUse` `protect.read_only` hard-denies edits to `taxes/**` from BOTH root and subdir!
    let payload = serde_json::to_vec(&json!({
        "session_id": "sess-nongit-protect",
        "tool_name": "Write",
        "tool_input": { "file_path": "taxes/2025-return.pdf" }
    }))
    .unwrap();
    for dir in [&h.ws, &sub] {
        let hook_out = h.cmd_in(
            dir,
            &["hook", "pre-tool-use", "--client", "claude-code"],
            &[("MNEMO_GUARDRAILS", "off")],
            Some(&payload),
        );
        assert_eq!(
            hook_out.status.code(),
            Some(2),
            "PreToolUse protect.read_only must hard-deny in non-git dir {}: stdout={} stderr={}",
            dir.display(),
            String::from_utf8_lossy(&hook_out.stdout),
            String::from_utf8_lossy(&hook_out.stderr)
        );
        let v: Value = serde_json::from_slice(&hook_out.stdout).unwrap();
        assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "deny");
    }
}

#[test]
fn non_git_onboard_absorb_and_undo_work_cleanly() {
    let h = Harness::new();
    std::fs::create_dir_all(h.ws.join("docs/adr")).unwrap();
    std::fs::write(
        h.ws.join("docs/adr/0001-local-first.md"),
        "# ADR 0001: Local-first encrypted storage\n\n## Decision\nKeep all notes in one local encrypted file.\n",
    )
    .unwrap();

    // `mnemo onboard` in a non-git folder creates `.mnemo/project.mnemo`, wires editor, skips `.git/info/exclude`.
    let ob = h.mnemo(&["onboard", "--client", "cursor", "--no-model", "--yes"]);
    assert!(
        ob.status.success(),
        "onboard failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob.stdout),
        String::from_utf8_lossy(&ob.stderr)
    );
    assert!(h.ws.join(".mnemo/project.mnemo").is_file());
    assert!(h.ws.join(".cursor/mcp.json").is_file());
    assert!(h.ws.join(".cursor/rules/mnemo.mdc").is_file());
    assert!(!h.ws.join(".git").exists(), "onboard must not create .git");

    // Verify REV-048.3 rule card content was written into `.cursor/rules/mnemo.mdc`.
    let rule = std::fs::read_to_string(h.ws.join(".cursor/rules/mnemo.mdc")).unwrap();
    assert!(
        rule.contains("--attach"),
        "rule missing --attach guidance: {rule}"
    );
    assert!(
        rule.contains("--from-json -"),
        "rule missing --from-json - guidance: {rule}"
    );

    // `mnemo absorb --dry-run` works cleanly in non-git folder (skips git log, finds ADR).
    let abs = h.mnemo(&["absorb", "--dry-run"]);
    assert!(
        abs.status.success(),
        "absorb --dry-run failed: stdout={} stderr={}",
        String::from_utf8_lossy(&abs.stdout),
        String::from_utf8_lossy(&abs.stderr)
    );
    let abs_out = String::from_utf8_lossy(&abs.stdout);
    assert!(
        abs_out.contains("0001-local-first") || abs_out.contains("adr") || abs_out.contains("ADRs"),
        "expected ADR discovered in non-git absorb: {abs_out}"
    );

    // `mnemo onboard --undo` removes wired configs without touching `.mnemo/project.mnemo`.
    let undo = h.mnemo(&["onboard", "--client", "cursor", "--undo", "--yes"]);
    assert!(
        undo.status.success(),
        "onboard --undo failed: stdout={} stderr={}",
        String::from_utf8_lossy(&undo.stdout),
        String::from_utf8_lossy(&undo.stderr)
    );
    assert!(!h.ws.join(".cursor/rules/mnemo.mdc").exists());
    assert!(
        h.ws.join(".mnemo/project.mnemo").is_file(),
        "undo must preserve the brain"
    );
}

#[test]
fn home_dir_collision_guard_and_root_refusal() {
    let h = Harness::new();

    // Put BOTH personal.mnemo AND a stray project.mnemo under `$HOME/.mnemo/`.
    let home_mnemo = h.home.join(".mnemo");
    std::fs::create_dir_all(&home_mnemo).unwrap();
    let init_personal = h.cmd_in(&h.home, &["init", "--personal", "--no-prompt"], &[], None);
    assert!(
        init_personal.status.success(),
        "{}",
        String::from_utf8_lossy(&init_personal.stderr)
    );
    let stray = home_mnemo.join("project.mnemo");
    let init_stray = h.cmd_in(
        &h.home,
        &["init", "--no-prompt", stray.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        init_stray.status.success(),
        "{}",
        String::from_utf8_lossy(&init_stray.stderr)
    );

    // A child folder under `$HOME` must NEVER pick up `$HOME/.mnemo/project.mnemo` or `personal.mnemo`!
    let child = h.home.join("unrelated/sub");
    std::fs::create_dir_all(&child).unwrap();
    let stats_child = h.cmd_in(&child, &["stats"], &[], None);
    assert!(
        !stats_child.status.success(),
        "stray $HOME/.mnemo/project.mnemo must NEVER hijack child folder"
    );

    // Pathless `init` and `onboard` directly at `$HOME` MUST be refused!
    let init_home = h.cmd_in(&h.home, &["init", "--no-prompt"], &[], None);
    assert!(
        !init_home.status.success(),
        "pathless init at $HOME must fail"
    );
    let err_home = String::from_utf8_lossy(&init_home.stderr);
    assert!(
        err_home.contains("home directory") || err_home.contains("refusing"),
        "clear refusal error expected at $HOME: {err_home}"
    );

    let ob_home = h.cmd_in(
        &h.home,
        &["onboard", "--client", "cursor", "--no-model", "--yes"],
        &[],
        None,
    );
    assert!(!ob_home.status.success(), "onboard at $HOME must fail");

    // Pathless `init` and `onboard` at filesystem root `/` MUST be refused!
    #[cfg(unix)]
    {
        let root = Path::new("/");
        let init_root = h.cmd_in(root, &["init", "--no-prompt"], &[], None);
        assert!(!init_root.status.success(), "pathless init at / must fail");
        let ob_root = h.cmd_in(
            root,
            &["onboard", "--client", "cursor", "--no-model", "--yes"],
            &[],
            None,
        );
        assert!(!ob_root.status.success(), "onboard at / must fail");
    }
}

#[cfg(unix)]
#[test]
fn non_git_refuses_symlinked_mnemo_dir_and_brain_file() {
    let h = Harness::new();

    // Real target brain in another directory.
    let target_ws = h._tmp.path().join("target-ws");
    std::fs::create_dir_all(&target_ws).unwrap();
    let init_t = h.cmd_in(&target_ws, &["init", "--no-prompt"], &[], None);
    assert!(init_t.status.success());

    // Case A: `.mnemo` itself is a symlink.
    let sym_dir_ws = h._tmp.path().join("sym-dir-ws");
    std::fs::create_dir_all(&sym_dir_ws).unwrap();
    std::os::unix::fs::symlink(target_ws.join(".mnemo"), sym_dir_ws.join(".mnemo")).unwrap();
    let s1 = h.cmd_in(&sym_dir_ws, &["stats"], &[], None);
    assert!(!s1.status.success());
    assert!(
        String::from_utf8_lossy(&s1.stderr).contains("symbolic link"),
        "expected symlink refusal: {}",
        String::from_utf8_lossy(&s1.stderr)
    );
    let ob1 = h.cmd_in(
        &sym_dir_ws,
        &["onboard", "--client", "cursor", "--no-model", "--yes"],
        &[],
        None,
    );
    assert!(!ob1.status.success());
    assert!(String::from_utf8_lossy(&ob1.stderr).contains("symbolic link"));

    // Case B: `.mnemo/project.mnemo` is a symlink.
    let sym_file_ws = h._tmp.path().join("sym-file-ws");
    std::fs::create_dir_all(sym_file_ws.join(".mnemo")).unwrap();
    std::os::unix::fs::symlink(
        target_ws.join(".mnemo/project.mnemo"),
        sym_file_ws.join(".mnemo/project.mnemo"),
    )
    .unwrap();
    let s2 = h.cmd_in(&sym_file_ws, &["stats"], &[], None);
    assert!(!s2.status.success());
    assert!(
        String::from_utf8_lossy(&s2.stderr).contains("symbolic link"),
        "expected symlink refusal: {}",
        String::from_utf8_lossy(&s2.stderr)
    );
}

#[test]
fn non_git_workspace_seamlessly_adopted_after_git_init_and_via_mcp_roots_list() {
    let h = Harness::new();
    let sub = h.ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();

    // 1. Create non-git workspace brain and store a keyed fact via `commit --from-json -`.
    let init = h.mnemo(&["init", "--no-prompt", "--dimensions", "4"]);
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let batch = serde_json::to_vec(&json!({
        "facts": [{
            "key": "decision.migrated",
            "content": "Adopted seamlessly after git init",
            "memory_type": "semantic",
            "vector": [1.0, 0.0, 0.0, 0.0]
        }]
    }))
    .unwrap();
    let rem = h.cmd_in(&h.ws, &["commit", "--from-json", "-"], &[], Some(&batch));
    assert!(
        rem.status.success(),
        "{}",
        String::from_utf8_lossy(&rem.stderr)
    );

    // 2. Verify MCP `roots/list` binds to non-git workspace BEFORE `git init` (even from a subdir URI!).
    let outside = h._tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let verify_mcp_bind = |root_path: &Path| {
        let mut child = Command::new(bin())
            .args(["serve", "--mcp", "--shared"])
            .current_dir(&outside)
            .env("HOME", &h.home)
            .env("USERPROFILE", &h.home)
            .env("MNEMO_DEV_KEYSTORE", &h.keystore)
            .env("MNEMO_CACHE_DIR", h._tmp.path().join("cache"))
            .env_remove("CLAUDE_PROJECT_DIR")
            .env_remove("MNEMO_PASSPHRASE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut read_msg = || -> Value {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str(line.trim()).unwrap()
        };

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"roots": {"listChanged": true}}
                }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let init_resp = read_msg();
        assert_eq!(init_resp["id"], 1);

        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .unwrap();
        stdin.flush().unwrap();
        let roots_req = read_msg();
        assert_eq!(roots_req["method"], "roots/list");

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": roots_req["id"],
                "result": {
                    "roots": [{"uri": path_to_file_uri(root_path), "name": "ws"}]
                }
            })
        )
        .unwrap();
        stdin.flush().unwrap();

        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "get", "arguments": {"key": "decision.migrated"}}
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let get_resp = read_msg();
        let content_text = get_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            content_text.contains("Adopted seamlessly after git init"),
            "MCP roots/list failed to bind for {}: {get_resp}",
            root_path.display()
        );

        drop(stdin);
        let _ = child.wait();
    };

    verify_mcp_bind(&h.ws);
    verify_mcp_bind(&sub);

    // 3. Now run `git init` in the existing non-git workspace (Priority 1b migration safety)!
    let gi = Command::new("git")
        .args(["init"])
        .current_dir(&h.ws)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(gi.status.success(), "git init failed");
    assert!(!h.ws.join(".git/mnemo/project.mnemo").exists());

    // CLI from root and subdir must adopt `<ws>/.mnemo/project.mnemo` seamlessly!
    for dir in [&h.ws, &sub] {
        let got = h.cmd_in(dir, &["get", "--key", "decision.migrated"], &[], None);
        assert!(
            got.status.success(),
            "get after git init in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&got.stderr)
        );
        assert!(String::from_utf8_lossy(&got.stdout).contains("Adopted seamlessly after git init"));
    }

    // `mnemo onboard` after `git init` must adopt `.mnemo/project.mnemo` (NOT create a duplicate `.git/mnemo/project.mnemo`)!
    let ob = h.mnemo(&["onboard", "--client", "cursor", "--no-model", "--yes"]);
    assert!(
        ob.status.success(),
        "onboard after git init failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob.stdout),
        String::from_utf8_lossy(&ob.stderr)
    );
    assert!(
        !h.ws.join(".git/mnemo/project.mnemo").exists(),
        "onboard must adopt existing .mnemo/project.mnemo instead of creating a duplicate .git/mnemo/project.mnemo"
    );

    // MCP `roots/list` after `git init` must ALSO adopt `.mnemo/project.mnemo`!
    verify_mcp_bind(&h.ws);
}
