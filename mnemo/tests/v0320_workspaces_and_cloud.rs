//! v0.32.0 integration tests (`REV-050.1`, `spec.v0320`):
//! 1. `mnemo onboard --brain <custom-dir>/finance.mnemo` in BOTH Git and non-git
//!    workspaces (arbitrary filename, zero `.mnemo/` dir created inside workspace,
//!    shared parent dir permissions untouched, zero-arg CLI from nested subdir,
//!    `detect_workspace_root`, `PreToolUse` `protect.read_only`, `onboard --undo`
//!    leaves brain and binding intact, adopts existing brain, `--print` writes nothing).
//! 2. Cloud-synced folder auto-default (simulated `HOME/Library/Mobile Documents/...`,
//!    `HOME/Library/CloudStorage/...`, and `HOME/Documents/...` -> auto-places brain
//!    under `~/.mnemo/brains/<slug>-<hash>.mnemo`, `$MNEMO_BRAIN_DIR`, or
//!    `default_brain_dir`; binds `workspaces.json`; prints 1-line notice; refuses
//!    `--brain` targeting a synced folder; allows `*.nosync` local folders).
//! 3. MCP `roots/list` auto-discovery resolving `workspaces.json`-bound Git and
//!    non-git workspaces and `.mnemo.nosync` workspaces (confirming MCP never
//!    mutates `workspaces.json`).
//! 4. `mnemo inspect <external-brain>` reverse lookup finding `workspace_root`
//!    for git ref-drift checks.
//! 5. `mnemo brain move <dest>` moving existing `.mnemo/project.mnemo` and
//!    `.git/mnemo/project.mnemo` to a dedicated local folder, cleaning old
//!    `.mnemo-shared/`, updating `workspaces.json`, reopening seamlessly with
//!    zero key re-entry, and refusing locked / synced / existing targets.
//! 6. `mnemo workspaces list`, `unbind`, `prune`, and `mnemo doctor` stale and
//!    conflict warnings.
//! 7. `.mnemo.nosync/project.mnemo` discovery parity across CLI, hooks, MCP,
//!    migrated git repo, and `inspect`.
//! 8. Security & split-brain guards (RB-011.2): symlink refusal on `~/.mnemo`,
//!    `workspaces.json`, `.mnemo.nosync`, and target brain; `$HOME` and `/`
//!    blocked as workspace keys on write and read; loud dual-brain error when
//!    both in-workspace brain and `workspaces.json` binding (or both `.mnemo`
//!    and `.mnemo.nosync`) exist.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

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
            .env_remove("MNEMO_BRAIN_DIR")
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

    fn git_in_with_env(&self, dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) {
        let mut c = Command::new("git");
        c.args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .stdin(Stdio::null());
        for (k, v) in extra_env {
            c.env(k, v);
        }
        let out = c.output().expect("git should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn git_in(&self, dir: &Path, args: &[&str]) {
        self.git_in_with_env(dir, args, &[]);
    }

    fn commit_fact(&self, dir: &Path, key: &str, content: &str, refs: &[&str]) -> Output {
        let mut vec = vec![0.0f32; 384];
        vec[0] = 1.0;
        let mut fact = json!({
            "key": key,
            "content": content,
            "memory_type": "semantic",
            "vector": vec,
            "confirm": true,
        });
        if !refs.is_empty() {
            fact["refs"] = json!(refs);
        }
        let batch = serde_json::to_vec(&json!({ "facts": [fact] })).unwrap();
        self.cmd_in(dir, &["commit", "--from-json", "-"], &[], Some(&batch))
    }

    fn spawn_mcp(&self, dir: &Path) -> Child {
        self.spawn_mcp_with_args(dir, &[])
    }

    fn spawn_mcp_with_args(&self, dir: &Path, extra_args: &[&str]) -> Child {
        Command::new(bin())
            .args(["serve", "--mcp", "--shared"])
            .args(extra_args)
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
            .env_remove("MNEMO_BRAIN_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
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

fn read_json_line(reader: &mut BufReader<std::process::ChildStdout>) -> Value {
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "MCP server closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON from MCP: {e}\n{line}"))
}

fn send_json(stdin: &mut std::process::ChildStdin, v: &Value) {
    writeln!(stdin, "{}", serde_json::to_string(v).unwrap()).unwrap();
    stdin.flush().unwrap();
}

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

fn http_get(port: u16, target: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let req =
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (head, body) = resp.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, body.to_string())
}

fn spawn_inspector(h: &Harness, cwd: &Path, brain: &Path) -> Inspector {
    let mut child = Command::new(bin())
        .args(["inspect", brain.to_str().unwrap()])
        .current_dir(cwd)
        .env("HOME", &h.home)
        .env("USERPROFILE", &h.home)
        .env("MNEMO_DEV_KEYSTORE", &h.keystore)
        .env("MNEMO_CACHE_DIR", h._tmp.path().join("cache"))
        .env("MNEMO_MODEL_BASE_URL", "http://127.0.0.1:9")
        .env_remove("MNEMO_PASSPHRASE")
        .env_remove("MNEMO_KEY")
        .env_remove("MNEMO_KEY_FILE")
        .env_remove("MNEMO_KEY_COMMAND")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let url = loop {
        match lines.next() {
            Some(Ok(l)) if l.starts_with("http://") => break l,
            Some(Ok(_)) => continue,
            _ => {
                let mut err = String::new();
                let _ = child.stderr.take().unwrap().read_to_string(&mut err);
                panic!("mnemo inspect exited before printing URL: {err}");
            }
        }
    };
    let rest = url.strip_prefix("http://127.0.0.1:").unwrap();
    let (port_s, q) = rest.split_once("/?c=").unwrap();
    let port: u16 = port_s.parse().unwrap();
    let code = q.trim().to_string();
    let (status, body) = http_get(port, &format!("/api/session?c={code}"));
    assert_eq!(status, 200, "inspect session exchange failed: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let token = v["token"].as_str().unwrap().to_string();
    Inspector { child, port, token }
}

// =========================================================================
// 1. `mnemo onboard --brain <custom-dir>/finance.mnemo` in non-git & Git
// =========================================================================

#[test]
fn onboard_brain_nongit_and_git_custom_folder_subdir_guardrail_and_undo() {
    let h = Harness::new();

    // Shared parent directory with 0755 permissions — mnemo must NEVER chmod it.
    let shared_brains = h._tmp.path().join("Brains");
    std::fs::create_dir_all(&shared_brains).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shared_brains, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // --- Part 1A: Non-git workspace ---
    let sub = h.ws.join("nested/deep");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(h.ws.join("taxes")).unwrap();
    std::fs::write(h.ws.join("taxes/2025-return.pdf"), "tax").unwrap();
    std::fs::write(h.ws.join("budget.md"), "# Budget\n").unwrap();
    let custom_brain = shared_brains.join("finance.mnemo");

    // `--print` writes NOTHING (neither brain nor workspaces.json).
    let preview = h.cmd_in(
        &h.ws,
        &[
            "onboard",
            "--brain",
            custom_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--print",
        ],
        &[],
        None,
    );
    assert!(
        preview.status.success(),
        "onboard --print failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(!custom_brain.exists(), "--print must not create brain");
    assert!(
        !h.home.join(".mnemo/workspaces.json").exists(),
        "--print must not write workspaces.json"
    );

    // Real run creates custom_brain, binds workspaces.json, creates ZERO `.mnemo/` in workspace.
    let ob = h.cmd_in(
        &h.ws,
        &[
            "onboard",
            "--brain",
            custom_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob.status.success(),
        "onboard --brain failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob.stdout),
        String::from_utf8_lossy(&ob.stderr)
    );
    assert!(custom_brain.is_file(), "custom brain file must exist");
    assert!(
        !h.ws.join(".mnemo").exists(),
        "must NOT create .mnemo/ inside workspace"
    );
    assert!(h.home.join(".mnemo/workspaces.json").is_file());

    // Verify permissions on Unix: shared parent untouched (0755), ~/.mnemo (0700), workspaces.json (0600).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent_mode = std::fs::metadata(&shared_brains)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            parent_mode, 0o755,
            "existing shared parent dir must NEVER be chmodded"
        );
        let mnemo_home_mode = std::fs::metadata(h.home.join(".mnemo"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mnemo_home_mode, 0o700, "~/.mnemo must be mode 0700");
        let ws_json_mode = std::fs::metadata(h.home.join(".mnemo/workspaces.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(ws_json_mode, 0o600, "workspaces.json must be mode 0600");
    }

    // Zero-arg CLI from nested subdirectory resolves bound brain AND workspace_root = h.ws.
    let rem = h.commit_fact(
        &sub,
        "decision.budget",
        "Keep emergency fund at 6 months",
        &[],
    );
    assert!(
        rem.status.success(),
        "subdir commit failed: {}",
        String::from_utf8_lossy(&rem.stderr)
    );
    let rec = h.cmd_in(&sub, &["get", "--key", "decision.budget"], &[], None);
    assert!(rec.status.success());
    assert!(String::from_utf8_lossy(&rec.stdout).contains("6 months"));

    // Workspace-relative `link --role canonical` from nested subdir uses workspace_root = h.ws.
    let link = h.cmd_in(
        &sub,
        &["link", "../../budget.md", "--role", "canonical"],
        &[],
        None,
    );
    assert!(
        link.status.success(),
        "link from subdir failed: {}",
        String::from_utf8_lossy(&link.stderr)
    );

    // PreToolUse `protect.read_only` hard-deny from nested subdir resolves workspace_root = h.ws!
    let pol = h.cmd_in(
        &sub,
        &["policy", "set", "--preset", "personal-finance"],
        &[],
        None,
    );
    assert!(
        pol.status.success(),
        "policy set failed: {}",
        String::from_utf8_lossy(&pol.stderr)
    );
    let protected_file = h.ws.join("taxes/2025-return.pdf");
    let hook_in = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": protected_file.to_str().unwrap() }
    })
    .to_string();
    let ptu = h.cmd_in(
        &sub,
        &["hook", "pre-tool-use", "--client", "cursor"],
        &[],
        Some(hook_in.as_bytes()),
    );
    assert_eq!(
        ptu.status.code(),
        Some(2),
        "PreToolUse must hard-deny protected file via bound workspace_root: stdout={} stderr={}",
        String::from_utf8_lossy(&ptu.stdout),
        String::from_utf8_lossy(&ptu.stderr)
    );

    // `onboard --undo --yes` unwires editor config cleanly without deleting brain or binding.
    let undo = h.cmd_in(
        &h.ws,
        &["onboard", "--client", "cursor", "--undo", "--yes"],
        &[],
        None,
    );
    assert!(
        undo.status.success(),
        "onboard --undo failed: {}",
        String::from_utf8_lossy(&undo.stderr)
    );
    let undo_out = String::from_utf8_lossy(&undo.stdout);
    assert!(
        undo_out.contains("finance.mnemo") && undo_out.contains("workspaces unbind"),
        "undo should print bound brain path and unbind hint: {undo_out}"
    );
    assert!(custom_brain.is_file(), "undo must preserve brain file");
    assert!(
        !h.ws.join(".cursor/rules/mnemo.mdc").exists(),
        "undo must remove cursor rule"
    );
    // Still discoverable via preserved binding!
    let stats_after_undo = h.cmd_in(&sub, &["stats"], &[], None);
    assert!(stats_after_undo.status.success());

    // --- Part 1B: Git workspace with `--brain` ---
    let git_repo = h._tmp.path().join("git-proj");
    let git_sub = git_repo.join("src/mod");
    std::fs::create_dir_all(&git_sub).unwrap();
    h.git_in(&git_repo, &["init"]);
    let git_custom_brain = shared_brains.join("git-custom.mnemo");

    let ob_git = h.cmd_in(
        &git_repo,
        &[
            "onboard",
            "--brain",
            git_custom_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob_git.status.success(),
        "git onboard --brain failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob_git.stdout),
        String::from_utf8_lossy(&ob_git.stderr)
    );
    assert!(git_custom_brain.is_file());
    assert!(
        !git_repo.join(".git/mnemo/project.mnemo").exists(),
        "git onboard --brain must not create .git/mnemo/project.mnemo"
    );
    let git_stats = h.cmd_in(&git_sub, &["stats"], &[], None);
    assert!(
        git_stats.status.success(),
        "git subdir stats failed: {}",
        String::from_utf8_lossy(&git_stats.stderr)
    );

    // Refuses `--brain` when an in-workspace brain ALREADY exists.
    let existing_ws = h._tmp.path().join("has-in-ws-brain");
    std::fs::create_dir_all(&existing_ws).unwrap();
    let init_existing = h.cmd_in(&existing_ws, &["init", "--no-prompt"], &[], None);
    assert!(init_existing.status.success());
    let alt_brain = shared_brains.join("conflict-alt.mnemo");
    let refuse_ob = h.cmd_in(
        &existing_ws,
        &[
            "onboard",
            "--brain",
            alt_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        !refuse_ob.status.success(),
        "onboard --brain must refuse when in-workspace brain already exists"
    );
    let refuse_err = String::from_utf8_lossy(&refuse_ob.stderr);
    assert!(
        refuse_err.contains("mnemo brain move"),
        "expected suggestion to use `mnemo brain move`: {refuse_err}"
    );

    // Adopting an EXISTING `.mnemo` file in place with `onboard --brain <existing> --yes`.
    let adopt_ws = h._tmp.path().join("adopt-ws");
    std::fs::create_dir_all(&adopt_ws).unwrap();
    let pre_existing = shared_brains.join("pre-existing.mnemo");
    assert!(h
        .cmd_in(
            &adopt_ws,
            &["init", "--no-prompt", pre_existing.to_str().unwrap()],
            &[],
            None,
        )
        .status
        .success());
    let ob_adopt = h.cmd_in(
        &adopt_ws,
        &[
            "onboard",
            "--brain",
            pre_existing.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob_adopt.status.success(),
        "adopting existing brain failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob_adopt.stdout),
        String::from_utf8_lossy(&ob_adopt.stderr)
    );
    assert!(h.cmd_in(&adopt_ws, &["stats"], &[], None).status.success());
}

// =========================================================================
// 2. Cloud-synced folder auto-default & `--brain` cloud refusal
// =========================================================================

#[test]
fn cloud_synced_auto_default_and_refusal() {
    let h = Harness::new();

    // 2A. Simulated iCloud Drive: HOME/Library/Mobile Documents/com~apple~CloudDocs/finance
    let icloud_ws = h
        .home
        .join("Library/Mobile Documents/com~apple~CloudDocs/Personal Finance");
    std::fs::create_dir_all(&icloud_ws).unwrap();
    let ob_icloud = h.cmd_in(
        &icloud_ws,
        &[
            "onboard",
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob_icloud.status.success(),
        "icloud onboard failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ob_icloud.stdout),
        String::from_utf8_lossy(&ob_icloud.stderr)
    );
    let out_icloud = String::from_utf8_lossy(&ob_icloud.stdout);
    assert!(
        out_icloud.contains("cloud-synced folder detected")
            && out_icloud.contains("workspaces.json"),
        "expected 1-line cloud-synced notice: {out_icloud}"
    );
    assert!(
        !icloud_ws.join(".mnemo").exists(),
        "cloud-synced folder must stay clean (no .mnemo/ inside)"
    );
    // Brain placed under ~/.mnemo/brains/personal-finance-<8hex>.mnemo
    let brains_dir = h.home.join(".mnemo/brains");
    let icloud_brains: Vec<PathBuf> = std::fs::read_dir(&brains_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mnemo"))
        .collect();
    assert_eq!(icloud_brains.len(), 1, "{icloud_brains:?}");
    let fname = icloud_brains[0].file_name().unwrap().to_string_lossy();
    assert!(
        fname.starts_with("personal-finance-") && fname.ends_with(".mnemo"),
        "unexpected slug filename: {fname}"
    );
    assert!(h.cmd_in(&icloud_ws, &["stats"], &[], None).status.success());

    // 2B. Simulated CloudStorage (Dropbox/OneDrive/Google Drive) honoring `$MNEMO_BRAIN_DIR`
    let cloud_ws = h.home.join("Library/CloudStorage/Dropbox/Client Notes");
    let custom_env_dir = h._tmp.path().join("env-brains");
    std::fs::create_dir_all(&cloud_ws).unwrap();
    let ob_cloud = h.cmd_in(
        &cloud_ws,
        &[
            "onboard",
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[("MNEMO_BRAIN_DIR", custom_env_dir.to_str().unwrap())],
        None,
    );
    assert!(
        ob_cloud.status.success(),
        "CloudStorage onboard failed: {}",
        String::from_utf8_lossy(&ob_cloud.stderr)
    );
    assert!(!cloud_ws.join(".mnemo").exists());
    let env_brains: Vec<PathBuf> = std::fs::read_dir(&custom_env_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mnemo"))
        .collect();
    assert_eq!(env_brains.len(), 1, "expected brain under MNEMO_BRAIN_DIR");
    assert!(h.cmd_in(&cloud_ws, &["stats"], &[], None).status.success());

    // 2C. Simulated HOME/Documents/<proj> without `.nosync` honoring `default_brain_dir` in workspaces.json!
    let cfg_default_dir = h._tmp.path().join("cfg-default-brains");
    let ws_json_path = h.home.join(".mnemo/workspaces.json");
    let mut reg_val: Value =
        serde_json::from_slice(&std::fs::read(&ws_json_path).unwrap()).unwrap();
    reg_val["default_brain_dir"] = json!(cfg_default_dir.to_string_lossy().to_string());
    std::fs::write(
        &ws_json_path,
        serde_json::to_string_pretty(&reg_val).unwrap(),
    )
    .unwrap();

    let docs_ws = h.home.join("Documents/Taxes");
    std::fs::create_dir_all(&docs_ws).unwrap();
    let ob_docs = h.cmd_in(
        &docs_ws,
        &[
            "onboard",
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob_docs.status.success(),
        "Documents onboard failed: {}",
        String::from_utf8_lossy(&ob_docs.stderr)
    );
    assert!(!docs_ws.join(".mnemo").exists());
    let cfg_brains: Vec<PathBuf> = std::fs::read_dir(&cfg_default_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("mnemo"))
        .collect();
    assert_eq!(
        cfg_brains.len(),
        1,
        "expected brain under workspaces.json default_brain_dir"
    );
    assert!(h.cmd_in(&docs_ws, &["stats"], &[], None).status.success());

    // 2D. Folder WITH `*.nosync` under HOME/Documents stays normal local `.mnemo/project.mnemo`!
    let nosync_ws = h.home.join("Documents/LocalRepo.nosync/app");
    std::fs::create_dir_all(&nosync_ws).unwrap();
    let ob_nosync = h.cmd_in(
        &nosync_ws,
        &[
            "onboard",
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(ob_nosync.status.success());
    assert!(
        nosync_ws.join(".mnemo/project.mnemo").is_file(),
        "*.nosync workspace should use normal in-workspace brain without cloud redirect"
    );

    // 2E. `--brain` targeting a cloud-synced folder MUST be refused!
    let synced_target = h.home.join("Library/Mobile Documents/bad.mnemo");
    let refuse_synced = h.cmd_in(
        &h.ws,
        &[
            "onboard",
            "--brain",
            synced_target.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        !refuse_synced.status.success(),
        "--brain into iCloud Drive must be refused"
    );
    let err = String::from_utf8_lossy(&refuse_synced.stderr);
    assert!(
        err.contains("cloud-synced"),
        "expected clear cloud-synced refusal: {err}"
    );
    let docs_target = h.home.join("Documents/bad.mnemo");
    let refuse_docs = h.cmd_in(
        &h.ws,
        &[
            "onboard",
            "--brain",
            docs_target.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        !refuse_docs.status.success(),
        "--brain into ~/Documents without .nosync must be refused"
    );
}

// =========================================================================
// 3. MCP `roots/list` auto-discovery & read-only guarantee
// =========================================================================

#[test]
fn mcp_roots_list_resolves_bound_workspace_without_mutating_registry() {
    let h = Harness::new();
    let ext_brain = h._tmp.path().join("Brains/mcp-bound.mnemo");

    let ob = h.cmd_in(
        &h.ws,
        &[
            "onboard",
            "--brain",
            ext_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(ob.status.success());

    let rem = h.commit_fact(
        &h.ws,
        "decision.mcp",
        "MCP bound workspace sentinel 42",
        &[],
    );
    assert!(
        rem.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&rem.stderr)
    );

    let ws_json_path = h.home.join(".mnemo/workspaces.json");
    let before_bytes = std::fs::read(&ws_json_path).unwrap();

    // Start unbound MCP server from an unrelated directory.
    let unrelated = h._tmp.path().join("unrelated");
    std::fs::create_dir_all(&unrelated).unwrap();
    let mut child = h.spawn_mcp(&unrelated);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "roots": { "listChanged": true } },
                "clientInfo": { "name": "test", "version": "0.1" }
            }
        }),
    );
    let _init_resp = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );

    let roots_req = read_json_line(&mut reader);
    assert_eq!(roots_req["method"], "roots/list");
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": roots_req["id"],
            "result": {
                "roots": [{ "uri": path_to_file_uri(&h.ws), "name": "bound-ws" }]
            }
        }),
    );

    // Call `recall` via MCP to confirm the bound external brain opened cleanly.
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "recall",
                "arguments": { "keywords": "sentinel 42" }
            }
        }),
    );
    let recall_resp = read_json_line(&mut reader);
    let text = recall_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        text.contains("sentinel 42"),
        "MCP recall must return fact from workspaces.json-bound brain: {recall_resp}"
    );

    drop(stdin);
    let _ = child.wait();

    // Confirm MCP NEVER mutated workspaces.json.
    let after_bytes = std::fs::read(&ws_json_path).unwrap();
    assert_eq!(
        before_bytes, after_bytes,
        "MCP server must never mutate ~/.mnemo/workspaces.json"
    );
}

// =========================================================================
// 4. `mnemo inspect <external-brain>` reverse lookup for ref-drift checks
// =========================================================================

#[test]
fn inspect_external_brain_reverse_lookup_detects_git_ref_drift() {
    let h = Harness::new();
    let repo = h._tmp.path().join("drift-repo");
    std::fs::create_dir_all(&repo).unwrap();
    h.git_in(&repo, &["init"]);
    std::fs::write(repo.join("README.md"), "v1\n").unwrap();
    h.git_in(&repo, &["add", "README.md"]);
    h.git_in(&repo, &["commit", "-m", "initial"]);

    let ext_brain = h._tmp.path().join("ExternalBrains/drift-repo.mnemo");
    let ob = h.cmd_in(
        &repo,
        &[
            "onboard",
            "--brain",
            ext_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(ob.status.success());

    // Remember a fact referencing README.md at commit 1.
    let rem = h.commit_fact(
        &repo,
        "decision.readme",
        "README documents v1 behavior",
        &["file:README.md"],
    );
    assert!(
        rem.status.success(),
        "{}",
        String::from_utf8_lossy(&rem.stderr)
    );

    // Modify README.md and commit v2 with a strictly newer commit timestamp so the ref drifts!
    std::fs::write(repo.join("README.md"), "v2 changed\n").unwrap();
    h.git_in(&repo, &["add", "README.md"]);
    let future_date = format!(
        "{} +0000",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 120
    );
    h.git_in_with_env(
        &repo,
        &["commit", "-m", "update readme"],
        &[
            ("GIT_AUTHOR_DATE", &future_date),
            ("GIT_COMMITTER_DATE", &future_date),
        ],
    );

    // Run `mnemo inspect <external-brain>` from an unrelated directory!
    // Reverse lookup in `~/.mnemo/workspaces.json` must resolve `repo` and detect ref drift.
    let unrelated = h._tmp.path().join("elsewhere");
    std::fs::create_dir_all(&unrelated).unwrap();
    let ins = spawn_inspector(&h, &unrelated, &ext_brain);
    let (status, body) = http_get(ins.port, &format!("/api/overview?t={}", ins.token));
    assert_eq!(status, 200, "overview failed: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let stale_count = v["epistemic"]["stale"].as_u64().unwrap_or(0);
    assert!(
        stale_count >= 1,
        "inspect reverse lookup must detect drifted git ref for external brain: {v}"
    );
}

// =========================================================================
// 5. `mnemo brain move <dest>` (non-git, git, sidecar cleanup, lock guard)
// =========================================================================

#[test]
fn brain_move_relocates_nongit_and_git_cleans_sidecar_and_unlocks_seamlessly() {
    let h = Harness::new();
    let brains_dir = h._tmp.path().join("DedicatedBrains");
    std::fs::create_dir_all(&brains_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&brains_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // 5A. Non-git workspace `.mnemo/project.mnemo` -> `DedicatedBrains/moved-nongit.mnemo`
    let init = h.cmd_in(&h.ws, &["init", "--no-prompt"], &[], None);
    assert!(init.status.success());
    let rem = h.commit_fact(&h.ws, "fact.move", "survives move seamlessly", &[]);
    assert!(
        rem.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&rem.stderr)
    );
    let old_nongit = h.ws.join(".mnemo/project.mnemo");
    mnemo_engine::sidecar_notes::write(&old_nongit, "hook.test", "1").unwrap();
    let old_sidecar = PathBuf::from(format!("{}.mnemo-shared", old_nongit.display()));
    assert!(old_sidecar.is_dir(), "expected sidecar directory");

    let dest_nongit = brains_dir.join("moved-nongit.mnemo");
    let mv = h.cmd_in(
        &h.ws,
        &["brain", "move", dest_nongit.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        mv.status.success(),
        "brain move (non-git) failed: stdout={} stderr={}",
        String::from_utf8_lossy(&mv.stdout),
        String::from_utf8_lossy(&mv.stderr)
    );
    assert!(dest_nongit.is_file());
    assert!(!old_nongit.exists(), "old brain should be gone");
    assert!(
        !old_sidecar.exists(),
        "old .mnemo-shared/ should be removed"
    );
    assert!(
        !h.ws.join(".mnemo").exists(),
        "empty .mnemo/ should be removed"
    );

    // Shared parent dir permissions remain untouched (0755).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&brains_dir).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    // Reopens seamlessly with ZERO key re-entry (salt-hex keychain lookup).
    let rec = h.cmd_in(&h.ws, &["get", "--key", "fact.move"], &[], None);
    assert!(
        rec.status.success(),
        "get after move failed: {}",
        String::from_utf8_lossy(&rec.stderr)
    );
    assert!(String::from_utf8_lossy(&rec.stdout).contains("survives move seamlessly"));

    // 5B. Git workspace `.git/mnemo/project.mnemo` -> `DedicatedBrains/moved-git.mnemo`
    let repo = h._tmp.path().join("move-git-repo");
    let repo_sub = repo.join("sub");
    std::fs::create_dir_all(&repo_sub).unwrap();
    h.git_in(&repo, &["init"]);
    assert!(h
        .cmd_in(&repo, &["init", "--no-prompt"], &[], None)
        .status
        .success());
    assert!(h
        .commit_fact(&repo, "fact.git", "git brain moved", &[])
        .status
        .success());
    let old_git = repo.join(".git/mnemo/project.mnemo");
    mnemo_engine::sidecar_notes::write(&old_git, "hook.test", "1").unwrap();
    let old_git_sidecar = PathBuf::from(format!("{}.mnemo-shared", old_git.display()));
    assert!(old_git.is_file());
    assert!(old_git_sidecar.is_dir());

    let dest_git = brains_dir.join("moved-git.mnemo");
    let mv_git = h.cmd_in(
        &repo_sub,
        &["brain", "move", dest_git.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        mv_git.status.success(),
        "brain move (git) failed: stdout={} stderr={}",
        String::from_utf8_lossy(&mv_git.stdout),
        String::from_utf8_lossy(&mv_git.stderr)
    );
    assert!(dest_git.is_file());
    assert!(!old_git.exists());
    assert!(!old_git_sidecar.exists());
    let rec_git = h.cmd_in(&repo_sub, &["get", "--key", "fact.git"], &[], None);
    assert!(rec_git.status.success());
    assert!(String::from_utf8_lossy(&rec_git.stdout).contains("git brain moved"));

    // 5C. Refuses moving into an existing file or cloud-synced folder.
    let mv_dup = h.cmd_in(
        &repo,
        &["brain", "move", dest_nongit.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        !mv_dup.status.success(),
        "must refuse overwriting existing destination"
    );
    let mv_cloud = h.cmd_in(
        &repo,
        &[
            "brain",
            "move",
            h.home.join("Documents/bad-move.mnemo").to_str().unwrap(),
        ],
        &[],
        None,
    );
    assert!(
        !mv_cloud.status.success(),
        "must refuse moving into cloud-synced folder"
    );

    // 5D. Refuses moving while another process holds an exclusive lock on the brain.
    let locked_guard = mnemo_engine::try_acquire_move_lock(&dest_git).unwrap();
    let dest_blocked = brains_dir.join("should-not-move.mnemo");
    let mv_locked = h.cmd_in(
        &repo,
        &["brain", "move", dest_blocked.to_str().unwrap()],
        &[],
        None,
    );
    drop(locked_guard);
    assert!(
        !mv_locked.status.success(),
        "must refuse moving a locked brain"
    );
    assert!(!dest_blocked.exists(), "locked move must not create dest");
    assert!(dest_git.is_file(), "locked move must leave source intact");
}

// =========================================================================
// 6. `mnemo workspaces list|unbind|prune` and `mnemo doctor` stale warnings
// =========================================================================

#[test]
fn workspaces_list_unbind_prune_and_doctor_stale_warnings() {
    let h = Harness::new();
    let ws1 = h._tmp.path().join("ws-live");
    let ws2 = h._tmp.path().join("ws-stale");
    std::fs::create_dir_all(&ws1).unwrap();
    std::fs::create_dir_all(&ws2).unwrap();
    let brain1 = h._tmp.path().join("Brains/live.mnemo");
    let brain2 = h._tmp.path().join("Brains/stale.mnemo");

    for (w, b) in [(&ws1, &brain1), (&ws2, &brain2)] {
        let ob = h.cmd_in(
            w,
            &[
                "onboard",
                "--brain",
                b.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        );
        assert!(ob.status.success());
    }

    // Delete ws2's directory (keeping brain2 file) to make ws2 stale!
    std::fs::remove_dir_all(&ws2).unwrap();

    // `mnemo workspaces list` marks ws1 [ok] and ws2 [stale].
    let list = h.cmd_in(&ws1, &["workspaces", "list"], &[], None);
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("[ok]"), "{list_out}");
    assert!(list_out.contains("[stale"), "{list_out}");

    // `mnemo doctor --format json` warns on the stale binding!
    let doc = h.cmd_in(&ws1, &["doctor", "--format", "json"], &[], None);
    assert!(
        doc.status.success(),
        "doctor failed: {}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let doc_json: Value = serde_json::from_slice(&doc.stdout).unwrap();
    let ws_check = doc_json["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "workspaces")
        .expect("doctor must include `workspaces` check");
    assert_eq!(ws_check["status"], "warn", "{ws_check}");
    assert_eq!(ws_check["count"], 1, "{ws_check}");

    // `mnemo workspaces prune --dry-run` does not modify registry.
    let dry = h.cmd_in(&ws1, &["workspaces", "prune", "--dry-run"], &[], None);
    assert!(dry.status.success());
    assert!(String::from_utf8_lossy(&dry.stdout).contains("would prune"));

    // `mnemo workspaces prune` removes ws2 without deleting brain2!
    let prune = h.cmd_in(&ws1, &["workspaces", "prune"], &[], None);
    assert!(prune.status.success());
    assert!(brain2.is_file(), "prune must NEVER delete .mnemo files");

    // After prune, `workspaces list` has only ws1 `[ok]`.
    let list2 = h.cmd_in(&ws1, &["workspaces", "list", "--json"], &[], None);
    assert!(list2.status.success());
    let arr: Vec<Value> = serde_json::from_slice(&list2.stdout).unwrap();
    assert_eq!(arr.len(), 1, "{arr:?}");
    assert_eq!(arr[0]["status"], "ok");

    // `mnemo workspaces unbind` removes ws1 binding without deleting brain1.
    let unbind = h.cmd_in(&ws1, &["workspaces", "unbind"], &[], None);
    assert!(unbind.status.success());
    assert!(brain1.is_file(), "unbind must NEVER delete .mnemo files");
    let list3 = h.cmd_in(&ws1, &["workspaces", "list", "--json"], &[], None);
    let arr3: Vec<Value> = serde_json::from_slice(&list3.stdout).unwrap();
    assert!(arr3.is_empty(), "{arr3:?}");
}

// =========================================================================
// 7. `.mnemo.nosync/project.mnemo` discovery parity (CLI, hook, MCP, git, inspect)
// =========================================================================

#[test]
fn dot_mnemo_nosync_parity_across_cli_hook_mcp_git_and_inspect() {
    let h = Harness::new();
    let ws = h._tmp.path().join("nosync-ws");
    let sub = ws.join("a/b");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(ws.join(".mnemo.nosync")).unwrap();
    std::fs::create_dir_all(ws.join("taxes")).unwrap();
    std::fs::write(ws.join("taxes/secret.pdf"), "pdf").unwrap();

    let nosync_brain = ws.join(".mnemo.nosync/project.mnemo");
    let init = h.cmd_in(
        &ws,
        &["init", "--no-prompt", nosync_brain.to_str().unwrap()],
        &[],
        None,
    );
    assert!(init.status.success());

    // Zero-arg CLI from nested subdir discovers `.mnemo.nosync/project.mnemo`.
    let rem = h.commit_fact(&sub, "fact.nosync", "nosync parity verified", &[]);
    assert!(
        rem.status.success(),
        "{}",
        String::from_utf8_lossy(&rem.stderr)
    );
    let rec = h.cmd_in(&sub, &["get", "--key", "fact.nosync"], &[], None);
    assert!(rec.status.success());
    assert!(String::from_utf8_lossy(&rec.stdout).contains("nosync parity verified"));

    // Hook `PreToolUse` hard-deny works with `.mnemo.nosync/project.mnemo`.
    assert!(h
        .cmd_in(
            &sub,
            &["policy", "set", "--preset", "personal-finance"],
            &[],
            None
        )
        .status
        .success());
    let hook_in = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": ws.join("taxes/secret.pdf").to_str().unwrap() }
    })
    .to_string();
    let ptu = h.cmd_in(
        &sub,
        &["hook", "pre-tool-use", "--client", "cursor"],
        &[],
        Some(hook_in.as_bytes()),
    );
    assert_eq!(
        ptu.status.code(),
        Some(2),
        "PreToolUse must deny via .mnemo.nosync"
    );

    // MCP `roots/list` resolves `.mnemo.nosync/project.mnemo`.
    let unrelated = h._tmp.path().join("other");
    std::fs::create_dir_all(&unrelated).unwrap();
    let mut child = h.spawn_mcp(&unrelated);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "roots": { "listChanged": true } },
                "clientInfo": { "name": "test", "version": "0.1" }
            }
        }),
    );
    let _ = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let roots_req = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": roots_req["id"],
            "result": { "roots": [{ "uri": path_to_file_uri(&ws), "name": "nosync" }] }
        }),
    );
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "recall", "arguments": { "keywords": "nosync parity" } }
        }),
    );
    let resp = read_json_line(&mut reader);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("nosync parity verified"), "{resp}");
    drop(stdin);
    let _ = child.wait();

    // Migrated git repo (`git init`) seamlessly adopts `.mnemo.nosync/project.mnemo`
    // AND `inspect` resolves workspace_root for ref-drift checks!
    h.git_in(&ws, &["init"]);
    std::fs::write(ws.join("notes.md"), "v1\n").unwrap();
    h.git_in(&ws, &["add", "notes.md"]);
    h.git_in(&ws, &["commit", "-m", "v1"]);
    assert!(h
        .commit_fact(&sub, "decision.notes", "notes at v1", &["file:notes.md"])
        .status
        .success());
    std::fs::write(ws.join("notes.md"), "v2\n").unwrap();
    h.git_in(&ws, &["add", "notes.md"]);
    let future_date = format!(
        "{} +0000",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 120
    );
    h.git_in_with_env(
        &ws,
        &["commit", "-m", "v2"],
        &[
            ("GIT_AUTHOR_DATE", &future_date),
            ("GIT_COMMITTER_DATE", &future_date),
        ],
    );
    let ins = spawn_inspector(&h, &unrelated, &nosync_brain);
    let (status, body) = http_get(ins.port, &format!("/api/overview?t={}", ins.token));
    assert_eq!(status, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["epistemic"]["stale"].as_u64().unwrap_or(0) >= 1,
        "inspect must detect ref drift for .mnemo.nosync brain: {v}"
    );
}

// =========================================================================
// 8. Security & Split-Brain Guards (RB-011.2)
// =========================================================================

#[test]
fn split_brain_dual_brain_and_home_root_guards() {
    let h = Harness::new();

    // 8A. BOTH `.mnemo/project.mnemo` AND `.mnemo.nosync/project.mnemo` -> loud error naming BOTH!
    let ws_dual_dot = h._tmp.path().join("dual-dot");
    std::fs::create_dir_all(ws_dual_dot.join(".mnemo")).unwrap();
    std::fs::create_dir_all(ws_dual_dot.join(".mnemo.nosync")).unwrap();
    let b1 = ws_dual_dot.join(".mnemo/project.mnemo");
    let b2 = ws_dual_dot.join(".mnemo.nosync/project.mnemo");
    assert!(h
        .cmd_in(
            &ws_dual_dot,
            &["init", "--no-prompt", b1.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    assert!(h
        .cmd_in(
            &ws_dual_dot,
            &["init", "--no-prompt", b2.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    let stats_dual = h.cmd_in(&ws_dual_dot, &["stats"], &[], None);
    assert!(
        !stats_dual.status.success(),
        "must fail loudly on .mnemo + .mnemo.nosync"
    );
    let err_dual = String::from_utf8_lossy(&stats_dual.stderr);
    assert!(
        err_dual.contains(".mnemo/project.mnemo") || err_dual.contains(".mnemo\\project.mnemo"),
        "error must name .mnemo path: {err_dual}"
    );
    assert!(
        err_dual.contains(".mnemo.nosync"),
        "error must name .mnemo.nosync path: {err_dual}"
    );

    // 8B. BOTH in-workspace brain AND `workspaces.json` binding -> loud error naming BOTH!
    let ws_split = h._tmp.path().join("split-ws");
    std::fs::create_dir_all(&ws_split).unwrap();
    let bound_brain = h._tmp.path().join("Brains/bound-split.mnemo");
    assert!(h
        .cmd_in(
            &ws_split,
            &[
                "onboard",
                "--brain",
                bound_brain.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        )
        .status
        .success());
    // Manually create a second in-workspace brain at `.mnemo/project.mnemo`.
    std::fs::create_dir_all(ws_split.join(".mnemo")).unwrap();
    let in_ws_brain = ws_split.join(".mnemo/project.mnemo");
    assert!(h
        .cmd_in(
            &ws_split,
            &["init", "--no-prompt", in_ws_brain.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    let stats_split = h.cmd_in(&ws_split, &["stats"], &[], None);
    assert!(
        !stats_split.status.success(),
        "must fail loudly when both in-workspace brain and workspaces.json binding exist"
    );
    let err_split = String::from_utf8_lossy(&stats_split.stderr);
    assert!(
        err_split.contains("split-brain")
            && err_split.contains("bound-split.mnemo")
            && err_split.contains("workspaces unbind"),
        "expected loud dual-brain error naming both paths and resolution: {err_split}"
    );

    // `mnemo doctor` also flags the dual-brain conflict as an issue!
    let doc_conflict = h.cmd_in(
        &ws_split,
        &["doctor", bound_brain.to_str().unwrap(), "--format", "json"],
        &[],
        None,
    );
    assert!(doc_conflict.status.success());
    let doc_v: Value = serde_json::from_slice(&doc_conflict.stdout).unwrap();
    let ws_check = doc_v["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "workspaces")
        .expect("doctor must report workspaces check");
    assert_eq!(ws_check["status"], "issue", "{ws_check}");

    // 8B-2. Git repo with BOTH `.git/mnemo/project.mnemo` AND `workspaces.json` binding -> loud error!
    let git_split = h._tmp.path().join("git-split");
    std::fs::create_dir_all(&git_split).unwrap();
    h.git_in(&git_split, &["init"]);
    let git_bound = h._tmp.path().join("Brains/git-bound-split.mnemo");
    assert!(h
        .cmd_in(
            &git_split,
            &[
                "onboard",
                "--brain",
                git_bound.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        )
        .status
        .success());
    let git_in_ws = git_split.join(".git/mnemo/project.mnemo");
    std::fs::create_dir_all(git_in_ws.parent().unwrap()).unwrap();
    assert!(h
        .cmd_in(
            &git_split,
            &["init", "--no-prompt", git_in_ws.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    let git_stats_split = h.cmd_in(&git_split, &["stats"], &[], None);
    assert!(
        !git_stats_split.status.success(),
        "git repo with both .git/mnemo/project.mnemo and workspaces.json binding must fail loudly"
    );
    assert!(String::from_utf8_lossy(&git_stats_split.stderr).contains("split-brain"));

    // 8C. `$HOME` and `/` blocked on write (`onboard --brain`) AND on read (tampered registry)!
    let dummy_brain = h._tmp.path().join("Brains/dummy.mnemo");
    assert!(h
        .cmd_in(
            &h.ws,
            &["init", "--no-prompt", dummy_brain.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    let ob_home = h.cmd_in(
        &h.home,
        &[
            "onboard",
            "--brain",
            dummy_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        !ob_home.status.success(),
        "onboard --brain at $HOME must be refused"
    );

    // Inject tampered `$HOME` and `/` keys into `~/.mnemo/workspaces.json`.
    let canon_home = std::fs::canonicalize(&h.home).unwrap();
    let canon_dummy = std::fs::canonicalize(&dummy_brain).unwrap();
    let tampered = json!({
        "version": 1,
        "workspaces": {
            canon_home.to_string_lossy().to_string(): canon_dummy.to_string_lossy().to_string(),
            "/": canon_dummy.to_string_lossy().to_string()
        }
    });
    std::fs::create_dir_all(h.home.join(".mnemo")).unwrap();
    std::fs::write(
        h.home.join(".mnemo/workspaces.json"),
        serde_json::to_string_pretty(&tampered).unwrap(),
    )
    .unwrap();
    let child_dir = h.home.join("random-child");
    std::fs::create_dir_all(&child_dir).unwrap();
    let stats_child = h.cmd_in(&child_dir, &["stats"], &[], None);
    assert!(
        !stats_child.status.success(),
        "tampered $HOME or / key in workspaces.json must NEVER match child folder"
    );
    let stats_home = h.cmd_in(&h.home, &["stats"], &[], None);
    assert!(
        !stats_home.status.success(),
        "tampered $HOME key in workspaces.json must NEVER match $HOME"
    );
}

#[cfg(unix)]
#[test]
fn symlink_refusals_on_registry_nosync_and_target_brain() {
    use std::os::unix::fs::symlink;

    // 8D-1: Symlink on `~/.mnemo` refused!
    {
        let h = Harness::new();
        let fake_dir = h._tmp.path().join("fake-mnemo");
        std::fs::create_dir_all(&fake_dir).unwrap();
        symlink(&fake_dir, h.home.join(".mnemo")).unwrap();
        let out = h.cmd_in(&h.ws, &["workspaces", "list"], &[], None);
        assert!(!out.status.success(), "symlinked ~/.mnemo must be refused");
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }

    // 8D-2: Symlink on `~/.mnemo/workspaces.json` refused!
    {
        let h = Harness::new();
        std::fs::create_dir_all(h.home.join(".mnemo")).unwrap();
        let real_json = h._tmp.path().join("evil.json");
        std::fs::write(&real_json, r#"{"version":1,"workspaces":{}}"#).unwrap();
        symlink(&real_json, h.home.join(".mnemo/workspaces.json")).unwrap();
        let out = h.cmd_in(&h.ws, &["stats"], &[], None);
        assert!(
            !out.status.success(),
            "symlinked workspaces.json must be refused"
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }

    // 8D-3: Symlink on `<ws>/.mnemo.nosync` refused!
    {
        let h = Harness::new();
        let real_dir = h._tmp.path().join("real-nosync");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real_brain = real_dir.join("project.mnemo");
        assert!(h
            .cmd_in(
                &h.ws,
                &["init", "--no-prompt", real_brain.to_str().unwrap()],
                &[],
                None
            )
            .status
            .success());
        symlink(&real_dir, h.ws.join(".mnemo.nosync")).unwrap();
        let out = h.cmd_in(&h.ws, &["stats"], &[], None);
        assert!(
            !out.status.success(),
            "symlinked .mnemo.nosync must be refused"
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }

    // 8D-4: Symlink on target `brain_path` refused on `onboard --brain`!
    {
        let h = Harness::new();
        let real_brain = h._tmp.path().join("real.mnemo");
        assert!(h
            .cmd_in(
                &h.ws,
                &["init", "--no-prompt", real_brain.to_str().unwrap()],
                &[],
                None
            )
            .status
            .success());
        let link_brain = h._tmp.path().join("link.mnemo");
        symlink(&real_brain, &link_brain).unwrap();
        let out = h.cmd_in(
            &h.ws,
            &[
                "onboard",
                "--brain",
                link_brain.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        );
        assert!(
            !out.status.success(),
            "symlinked --brain target must be refused"
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }

    // 8D-5: Bound brain file replaced by a symlink after binding -> refused on discovery!
    {
        let h = Harness::new();
        let ext = h._tmp.path().join("Brains/tamper.mnemo");
        assert!(h
            .cmd_in(
                &h.ws,
                &[
                    "onboard",
                    "--brain",
                    ext.to_str().unwrap(),
                    "--client",
                    "cursor",
                    "--no-model",
                    "--no-bootstrap",
                    "--yes",
                ],
                &[],
                None,
            )
            .status
            .success());
        let other = h._tmp.path().join("Brains/other.mnemo");
        std::fs::rename(&ext, &other).unwrap();
        symlink(&other, &ext).unwrap();
        let out = h.cmd_in(&h.ws, &["stats"], &[], None);
        assert!(
            !out.status.success(),
            "bound brain replaced with symlink must be refused"
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("symbolic link"));
    }
}

// =========================================================================
// 9. RB-033.1: Linked Git worktree workspaces.json parity, onboard & move
// =========================================================================

#[test]
fn rb033_1_linked_git_worktree_parity_onboard_and_brain_move() {
    let h = Harness::new();
    let brains = h._tmp.path().join("Brains");
    std::fs::create_dir_all(&brains).unwrap();

    // 9A. Main checkout bound to external brain -> linked worktree inherits it everywhere.
    let main_repo = h._tmp.path().join("wt-main");
    std::fs::create_dir_all(&main_repo).unwrap();
    h.git_in(&main_repo, &["init"]);
    std::fs::create_dir_all(main_repo.join("taxes")).unwrap();
    std::fs::write(main_repo.join("taxes/2025.pdf"), "pdf").unwrap();
    std::fs::write(main_repo.join("README.md"), "# Main\n").unwrap();
    h.git_in(&main_repo, &["add", "."]);
    h.git_in(&main_repo, &["commit", "-m", "initial"]);

    let shared_brain = brains.join("wt-shared.mnemo");
    let ob = h.cmd_in(
        &main_repo,
        &[
            "onboard",
            "--brain",
            shared_brain.to_str().unwrap(),
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob.status.success(),
        "main onboard --brain failed: {}",
        String::from_utf8_lossy(&ob.stderr)
    );
    assert!(h
        .commit_fact(
            &main_repo,
            "decision.worktree",
            "Shared across linked worktrees sentinel 99",
            &[],
        )
        .status
        .success());
    assert!(h
        .cmd_in(
            &main_repo,
            &["policy", "set", "--preset", "personal-finance"],
            &[],
            None,
        )
        .status
        .success());

    let wt = h._tmp.path().join("wt-linked");
    h.git_in(
        &main_repo,
        &["worktree", "add", wt.to_str().unwrap(), "-b", "feat-wt"],
    );

    // CLI zero-arg from linked worktree resolves main checkout's bound brain!
    let get_wt = h.cmd_in(&wt, &["get", "--key", "decision.worktree"], &[], None);
    assert!(
        get_wt.status.success(),
        "linked worktree get failed: {}",
        String::from_utf8_lossy(&get_wt.stderr)
    );
    assert!(String::from_utf8_lossy(&get_wt.stdout).contains("sentinel 99"));

    // Hook PreToolUse from linked worktree resolves main checkout's bound brain!
    let hook_in = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": wt.join("taxes/2025.pdf").to_str().unwrap() }
    })
    .to_string();
    let ptu = h.cmd_in(
        &wt,
        &["hook", "pre-tool-use", "--client", "cursor"],
        &[],
        Some(hook_in.as_bytes()),
    );
    assert_eq!(
        ptu.status.code(),
        Some(2),
        "PreToolUse in linked worktree must hard-deny via inherited bound brain"
    );

    // MCP `roots/list` with linked worktree URI resolves main checkout's bound brain!
    let unrelated = h._tmp.path().join("elsewhere-wt");
    std::fs::create_dir_all(&unrelated).unwrap();
    let mut child = h.spawn_mcp(&unrelated);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "roots": { "listChanged": true } },
                "clientInfo": { "name": "test", "version": "0.1" }
            }
        }),
    );
    let _ = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let roots_req = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": roots_req["id"],
            "result": { "roots": [{ "uri": path_to_file_uri(&wt), "name": "linked-wt" }] }
        }),
    );
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "recall", "arguments": { "keywords": "sentinel 99" } }
        }),
    );
    let resp = read_json_line(&mut reader);
    let text = resp["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        text.contains("sentinel 99"),
        "MCP roots/list in linked worktree must resolve main checkout binding: {resp}"
    );
    drop(stdin);
    let _ = child.wait();

    // `mnemo onboard --yes` inside linked worktree is idempotent and NEVER creates `.git/mnemo/project.mnemo`!
    let ob_wt = h.cmd_in(
        &wt,
        &[
            "onboard",
            "--client",
            "cursor",
            "--no-model",
            "--no-bootstrap",
            "--yes",
        ],
        &[],
        None,
    );
    assert!(
        ob_wt.status.success(),
        "onboard in linked worktree failed: {}",
        String::from_utf8_lossy(&ob_wt.stderr)
    );
    assert!(
        !main_repo.join(".git/mnemo/project.mnemo").exists(),
        "onboard in linked worktree must NEVER create a split brain in .git/mnemo/"
    );

    // 9B. Moving `<common>/mnemo/project.mnemo` from a linked worktree binds `<main_repo>` so both share it!
    let main_repo2 = h._tmp.path().join("wt-move-main");
    std::fs::create_dir_all(&main_repo2).unwrap();
    h.git_in(&main_repo2, &["init"]);
    std::fs::write(main_repo2.join("a.txt"), "hello\n").unwrap();
    h.git_in(&main_repo2, &["add", "."]);
    h.git_in(&main_repo2, &["commit", "-m", "init"]);
    assert!(h
        .cmd_in(&main_repo2, &["init", "--no-prompt"], &[], None)
        .status
        .success());
    assert!(h
        .commit_fact(
            &main_repo2,
            "fact.wtmove",
            "moved from linked worktree",
            &[]
        )
        .status
        .success());

    let wt2 = h._tmp.path().join("wt-move-linked");
    h.git_in(
        &main_repo2,
        &["worktree", "add", wt2.to_str().unwrap(), "-b", "move-wt"],
    );
    let moved_dest = brains.join("moved-from-wt.mnemo");
    let mv = h.cmd_in(
        &wt2,
        &["brain", "move", moved_dest.to_str().unwrap()],
        &[],
        None,
    );
    assert!(
        mv.status.success(),
        "brain move from linked worktree failed: stdout={} stderr={}",
        String::from_utf8_lossy(&mv.stdout),
        String::from_utf8_lossy(&mv.stderr)
    );
    assert!(moved_dest.is_file());
    assert!(!main_repo2.join(".git/mnemo/project.mnemo").exists());

    // BOTH main_repo2 AND wt2 resolve the moved brain seamlessly!
    let get_main = h.cmd_in(&main_repo2, &["get", "--key", "fact.wtmove"], &[], None);
    assert!(
        get_main.status.success(),
        "main checkout must see brain moved from linked worktree: {}",
        String::from_utf8_lossy(&get_main.stderr)
    );
    assert!(String::from_utf8_lossy(&get_main.stdout).contains("moved from linked worktree"));
    let get_wt2 = h.cmd_in(&wt2, &["get", "--key", "fact.wtmove"], &[], None);
    assert!(get_wt2.status.success());
    assert!(String::from_utf8_lossy(&get_wt2.stdout).contains("moved from linked worktree"));
}

// =========================================================================
// 10. RB-033.2: MCP roots/list `:rw` attach workspace_root & non-git import
// =========================================================================

#[test]
fn rb033_2_mcp_roots_rw_attach_and_nongit_import_mnemoignore() {
    let h = Harness::new();
    let brains = h._tmp.path().join("Brains");
    std::fs::create_dir_all(&brains).unwrap();

    // 10A. MCP roots/list propagates workspace_root to `:rw` attached handles & primary policy!
    let ws = h._tmp.path().join("mcp-ignore-ws");
    std::fs::create_dir_all(ws.join("secret-area")).unwrap();
    std::fs::create_dir_all(ws.join("notes")).unwrap();
    std::fs::write(ws.join(".mnemoignore"), "secret-area/**\n").unwrap();
    std::fs::write(ws.join("secret-area/keys.txt"), "top secret").unwrap();
    std::fs::write(ws.join("notes/ok.md"), "# OK\n").unwrap();

    let primary_brain = brains.join("primary-mcp.mnemo");
    let personal_brain = brains.join("personal-rw.mnemo");
    assert!(h
        .cmd_in(
            &ws,
            &[
                "onboard",
                "--brain",
                primary_brain.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        )
        .status
        .success());
    assert!(h
        .cmd_in(
            &ws,
            &["init", "--no-prompt", personal_brain.to_str().unwrap()],
            &[],
            None,
        )
        .status
        .success());

    let unrelated = h._tmp.path().join("mcp-cwd-unrelated");
    std::fs::create_dir_all(&unrelated).unwrap();
    let attach_arg = format!("personal:{}:rw", personal_brain.display());
    let mut child = h.spawn_mcp_with_args(&unrelated, &["--attach", &attach_arg]);
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "roots": { "listChanged": true } },
                "clientInfo": { "name": "test", "version": "0.1" }
            }
        }),
    );
    let _ = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let roots_req = read_json_line(&mut reader);
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": roots_req["id"],
            "result": { "roots": [{ "uri": path_to_file_uri(&ws), "name": "mcp-ignore-ws" }] }
        }),
    );

    let mut vec384 = vec![0.0f32; 384];
    vec384[0] = 1.0;

    // Write targeting `:rw` personal brain with an ignored workspace ref MUST be rejected!
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "remember",
                "arguments": {
                    "brain": "personal",
                    "content": "Attempted secret ref",
                    "memory_type": "semantic",
                    "vector": vec384,
                    "refs": ["file:secret-area/keys.txt"]
                }
            }
        }),
    );
    let denied_resp = read_json_line(&mut reader);
    assert!(
        denied_resp.get("error").is_some(),
        "MCP :rw write with ignored ref under roots/list workspace must be rejected: {denied_resp}"
    );
    let err_msg = denied_resp["error"]["message"].as_str().unwrap_or("");
    assert!(
        err_msg.contains("ignored") || err_msg.contains("secret-area"),
        "expected ignore policy error: {denied_resp}"
    );

    // Write targeting `:rw` personal brain with an allowed ref MUST succeed!
    send_json(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "remember",
                "arguments": {
                    "brain": "personal",
                    "content": "Allowed note ref",
                    "memory_type": "semantic",
                    "vector": vec384,
                    "refs": ["file:notes/ok.md"]
                }
            }
        }),
    );
    let ok_resp = read_json_line(&mut reader);
    assert!(
        ok_resp.get("error").is_none(),
        "MCP :rw write with non-ignored ref should succeed: {ok_resp}"
    );
    drop(stdin);
    let _ = child.wait();

    // 10B. Non-git `import --from markdown` anchors `.mnemoignore` to workspace root
    //      (even when importing a subdirectory) AND skips `.mnemo/` and `.mnemo.nosync/`!
    let imp_ws = h._tmp.path().join("nongit-import-ws");
    std::fs::create_dir_all(imp_ws.join("docs/sub")).unwrap();
    std::fs::create_dir_all(imp_ws.join(".mnemo.nosync")).unwrap();
    std::fs::write(imp_ws.join(".mnemoignore"), "docs/sub/secret.md\n").unwrap();
    std::fs::write(
        imp_ws.join("docs/sub/keep.md"),
        "# Keep\nThis architecture decision should be imported.\n",
    )
    .unwrap();
    std::fs::write(
        imp_ws.join("docs/sub/secret.md"),
        "# Secret\nThis ignored file must never be imported.\n",
    )
    .unwrap();
    std::fs::write(
        imp_ws.join(".mnemo.nosync/internal.md"),
        "# Internal\nMust be skipped by SKIPPED_DIRS.\n",
    )
    .unwrap();
    let imp_brain = imp_ws.join(".mnemo.nosync/project.mnemo");
    assert!(h
        .cmd_in(
            &imp_ws,
            &["init", "--no-prompt", imp_brain.to_str().unwrap()],
            &[],
            None,
        )
        .status
        .success());

    // Importing `docs/sub` from `docs/sub` MUST still honor root `<imp_ws>/.mnemoignore`!
    let imp_sub = h.cmd_in(
        &imp_ws.join("docs/sub"),
        &[
            "import",
            "--from",
            "markdown",
            ".",
            "--dry-run",
            "--format",
            "json",
        ],
        &[],
        None,
    );
    assert!(
        imp_sub.status.success(),
        "import --from markdown subdir failed: {}",
        String::from_utf8_lossy(&imp_sub.stderr)
    );
    let report: Value = serde_json::from_slice(&imp_sub.stdout).unwrap();
    let items = report["items"].as_array().unwrap();
    let has_keep = items.iter().any(|i| {
        i["source_file"].as_str().unwrap_or("").contains("keep.md")
            && i["status"].as_str() != Some("skipped")
    });
    let secret_imported = items.iter().any(|i| {
        i["source_file"]
            .as_str()
            .unwrap_or("")
            .contains("secret.md")
            && i["status"].as_str() != Some("skipped")
    });
    assert!(has_keep, "keep.md should be planned for import: {report}");
    assert!(
        !secret_imported,
        "docs/sub/secret.md must be skipped by root .mnemoignore: {report}"
    );

    // Importing the whole workspace root MUST skip `.mnemo.nosync/internal.md`!
    let imp_root = h.cmd_in(
        &imp_ws,
        &[
            "import",
            "--from",
            "markdown",
            ".",
            "--dry-run",
            "--format",
            "json",
        ],
        &[],
        None,
    );
    assert!(imp_root.status.success());
    let root_report: Value = serde_json::from_slice(&imp_root.stdout).unwrap();
    let internal_seen = root_report["items"].as_array().unwrap().iter().any(|i| {
        i["source_file"]
            .as_str()
            .unwrap_or("")
            .contains("internal.md")
    });
    assert!(
        !internal_seen,
        ".mnemo.nosync/internal.md must be skipped by SKIPPED_DIRS: {root_report}"
    );
}

// =========================================================================
// 11. RB-033.3: Subdir unbind on split-brain, brain move rollback, inspect priority
// =========================================================================

#[test]
fn rb033_3_unbind_from_subdir_on_conflict_brain_move_rollback_and_inspect_priority() {
    let h = Harness::new();

    // 11A. Pathless `mnemo workspaces unbind` succeeds from nested subdir during split-brain!
    let ws = h._tmp.path().join("unbind-conflict-ws");
    let deep = ws.join("a/b/c");
    std::fs::create_dir_all(&deep).unwrap();
    let bound_brain = h._tmp.path().join("Brains/conflict-bound.mnemo");
    assert!(h
        .cmd_in(
            &ws,
            &[
                "onboard",
                "--brain",
                bound_brain.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        )
        .status
        .success());
    // Create duplicate in-workspace brain to trigger split-brain conflict.
    std::fs::create_dir_all(ws.join(".mnemo")).unwrap();
    let dup = ws.join(".mnemo/project.mnemo");
    assert!(h
        .cmd_in(
            &ws,
            &["init", "--no-prompt", dup.to_str().unwrap()],
            &[],
            None
        )
        .status
        .success());
    assert!(
        !h.cmd_in(&deep, &["stats"], &[], None).status.success(),
        "split-brain should fail stats before unbind"
    );

    // Pathless `mnemo workspaces unbind` from `a/b/c` MUST succeed and clear the conflict!
    let unbind = h.cmd_in(&deep, &["workspaces", "unbind"], &[], None);
    assert!(
        unbind.status.success(),
        "pathless unbind from subdir during split-brain failed: stdout={} stderr={}",
        String::from_utf8_lossy(&unbind.stdout),
        String::from_utf8_lossy(&unbind.stderr)
    );
    assert!(
        bound_brain.is_file(),
        "unbind must preserve external brain file"
    );
    assert!(
        h.cmd_in(&deep, &["stats"], &[], None).status.success(),
        "stats from subdir must succeed after unbind resolves conflict"
    );

    // 11B. `mnemo brain move` pre-validates malformed registry AND rolls back on save failure!
    let mv_ws = h._tmp.path().join("rollback-ws");
    std::fs::create_dir_all(&mv_ws).unwrap();
    assert!(h
        .cmd_in(&mv_ws, &["init", "--no-prompt"], &[], None)
        .status
        .success());
    let src_brain = mv_ws.join(".mnemo/project.mnemo");
    mnemo_engine::sidecar_notes::write(&src_brain, "hook.test", "1").unwrap();
    let src_sidecar = PathBuf::from(format!("{}.mnemo-shared", src_brain.display()));
    assert!(src_sidecar.is_dir());

    // Malformed workspaces.json -> fails BEFORE moving source or touching sidecar!
    let ws_json = h.home.join(".mnemo/workspaces.json");
    let saved_json = std::fs::read_to_string(&ws_json).unwrap();
    std::fs::write(&ws_json, "{not valid json").unwrap();
    let dest_bad = h._tmp.path().join("Brains/should-not-exist.mnemo");
    let mv_malformed = h.cmd_in(
        &mv_ws,
        &["brain", "move", dest_bad.to_str().unwrap()],
        &[],
        None,
    );
    assert!(!mv_malformed.status.success());
    assert!(
        src_brain.is_file(),
        "source must remain untouched on pre-validation failure"
    );
    assert!(
        src_sidecar.is_dir(),
        "sidecar must remain untouched on pre-validation failure"
    );
    assert!(!dest_bad.exists(), "dest must not exist");
    std::fs::write(&ws_json, &saved_json).unwrap();

    // Unix: read-only `~/.mnemo` causes registry save failure -> rolls back move & keeps sidecar!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let home_mnemo = h.home.join(".mnemo");
        std::fs::set_permissions(&home_mnemo, std::fs::Permissions::from_mode(0o500)).unwrap();
        let mv_ro = h.cmd_in(
            &mv_ws,
            &["brain", "move", dest_bad.to_str().unwrap()],
            &[],
            None,
        );
        std::fs::set_permissions(&home_mnemo, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            !mv_ro.status.success(),
            "move must fail when ~/.mnemo is read-only"
        );
        let err_ro = String::from_utf8_lossy(&mv_ro.stderr);
        assert!(
            err_ro.contains("rolled back"),
            "expected rollback message: {err_ro}"
        );
        assert!(
            src_brain.is_file(),
            "brain must be rolled back to source path"
        );
        assert!(
            src_sidecar.is_dir(),
            "old sidecar must not be deleted before registry save"
        );
        assert!(
            !dest_bad.exists(),
            "destination must not remain after rollback"
        );
    }

    // 11C. `inspect::detect_brain_workdir` prioritizes `reverse_lookup` over `.mnemo` ancestor name!
    let repo = h._tmp.path().join("inspect-priority-repo");
    std::fs::create_dir_all(&repo).unwrap();
    h.git_in(&repo, &["init"]);
    std::fs::write(repo.join("README.md"), "v1\n").unwrap();
    h.git_in(&repo, &["add", "README.md"]);
    h.git_in(&repo, &["commit", "-m", "v1"]);

    // Place bound external brain under `<tmp>/custom-vol/.mnemo/brains/finance.mnemo`
    // so an ancestor outside `$HOME` is literally named `.mnemo`!
    let nested_dot_mnemo_brain = h._tmp.path().join("custom-vol/.mnemo/brains/finance.mnemo");
    assert!(h
        .cmd_in(
            &repo,
            &[
                "onboard",
                "--brain",
                nested_dot_mnemo_brain.to_str().unwrap(),
                "--client",
                "cursor",
                "--no-model",
                "--no-bootstrap",
                "--yes",
            ],
            &[],
            None,
        )
        .status
        .success());
    assert!(h
        .commit_fact(
            &repo,
            "decision.readme",
            "README documents v1",
            &["file:README.md"],
        )
        .status
        .success());
    std::fs::write(repo.join("README.md"), "v2 drifted\n").unwrap();
    h.git_in(&repo, &["add", "README.md"]);
    let future_date = format!(
        "{} +0000",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 120
    );
    h.git_in_with_env(
        &repo,
        &["commit", "-m", "v2"],
        &[
            ("GIT_AUTHOR_DATE", &future_date),
            ("GIT_COMMITTER_DATE", &future_date),
        ],
    );

    let unrelated = h._tmp.path().join("inspect-elsewhere");
    std::fs::create_dir_all(&unrelated).unwrap();
    let ins = spawn_inspector(&h, &unrelated, &nested_dot_mnemo_brain);
    let (status, body) = http_get(ins.port, &format!("/api/overview?t={}", ins.token));
    assert_eq!(status, 200, "overview failed: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["epistemic"]["stale"].as_u64().unwrap_or(0) >= 1,
        "inspect reverse_lookup must preempt .mnemo ancestor heuristic and detect ref drift: {v}"
    );
}
