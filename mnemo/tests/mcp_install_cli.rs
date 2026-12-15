//! 12.3 step 3: `mnemo mcp install`. Every test runs the CLI with a
//! temporary `HOME`, `APPDATA` and `PATH` (holding at most a fake `claude`),
//! so nothing here reads or writes this machine's real client configs or
//! runs the real `claude` CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mnemo_engine::{KdfParams, Mnemo, MnemoConfig};
use serde_json::Value;
use tempfile::TempDir;

const CLEARED: &[&str] = &[
    "MNEMO_PASSPHRASE",
    "MNEMO_KEY",
    "MNEMO_KEY_FILE",
    "MNEMO_KEY_COMMAND",
    "MNEMO_DEV_KEYSTORE",
    "XDG_CONFIG_HOME",
    "CODEX_HOME",
    "T3CODE_HOME",
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
];

struct Env {
    dir: TempDir,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        for d in ["home", "appdata", "bin", "project/.git", "store"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        Env { dir }
    }
    fn p(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
    /// A passphrase brain at `rel`.
    fn brain(&self, rel: &str) -> PathBuf {
        let p = self.p(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let cfg = MnemoConfig {
            dimensions: 2,
            kdf: KdfParams::fast(),
            ..Default::default()
        };
        Mnemo::create(&p, "pw", cfg).unwrap().close().unwrap();
        p
    }
    /// A fake `claude` on the test's PATH that records its arguments.
    #[cfg(unix)]
    fn fake_claude(&self) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = self.p("bin/claude");
        let log = self.p("claude.log");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        log
    }
    fn run(&self, args: &[&str]) -> (bool, String, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
        c.arg("mcp").arg("install").args(args);
        for v in CLEARED {
            c.env_remove(v);
        }
        c.env("HOME", self.p("home"))
            .env("USERPROFILE", self.p("home"))
            .env("APPDATA", self.p("appdata"))
            .env("PATH", self.p("bin"))
            .env("MNEMO_DEV_NO_KEYCHAIN", "1")
            .current_dir(self.p("project"))
            .stdin(Stdio::null());
        let o = c.output().unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    }
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The three rules, on an entry in a project-scoped file.
fn project_rules(e: &Value) {
    let text = e.to_string();
    assert_eq!(e["command"], "mnemo", "{text}");
    let args: Vec<&str> = e["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(&args[..3], &["serve", "--mcp", "--shared"], "{text}");
    assert!(e.get("env").is_none(), "no secret: {text}");
    for a in &args {
        assert!(!Path::new(a).is_absolute(), "an absolute path: {text}");
        assert!(!a.contains("embed-cmd"), "{text}");
    }
}

#[test]
fn cursor_project_scope_writes_a_relative_entry() {
    let e = Env::new();
    let b = e.brain("project/brains/b.mnemo");
    let (ok, out, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(ok, "{err}");
    assert!(out.contains("project scope"), "{out}");
    let cfg = read_json(&e.p("project/.cursor/mcp.json"));
    let entry = &cfg["mcpServers"]["mnemo"];
    project_rules(entry);
    assert_eq!(entry["args"][3], "${workspaceFolder}/brains/b.mnemo");
    assert_eq!(entry["type"], "stdio");
    assert!(
        err.contains("MNEMO_PASSPHRASE"),
        "the passphrase brain's note: {err}"
    );
}

#[test]
fn cursor_user_scope_writes_absolute_paths_in_home() {
    let e = Env::new();
    let b = e.brain("elsewhere/b.mnemo");
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(ok, "{err}");
    let cfg = read_json(&e.p("home/.cursor/mcp.json"));
    let entry = &cfg["mcpServers"]["mnemo"];
    assert!(Path::new(entry["command"].as_str().unwrap()).is_absolute());
    let arg = entry["args"][3].as_str().unwrap();
    assert!(Path::new(arg).is_absolute(), "{arg}");
    assert_eq!(entry["args"][2], "--shared");
    assert!(entry.get("env").is_none());
}

#[test]
fn claude_code_without_claude_writes_mcp_json_with_the_project_variable() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    let (ok, _, err) = e.run(&["--client", "claude-code", "--yes", s(&b)]);
    assert!(ok, "{err}");
    let cfg = read_json(&e.p("project/.mcp.json"));
    let entry = &cfg["mcpServers"]["mnemo"];
    project_rules(entry);
    assert_eq!(entry["args"][3], "${CLAUDE_PROJECT_DIR:-.}/b.mnemo");
    // Local and user scopes need the `claude` CLI.
    let (ok, _, err) = e.run(&[
        "--client",
        "claude-code",
        "--scope",
        "local",
        "--yes",
        s(&b),
    ]);
    assert!(!ok && err.contains("`claude` isn't on the PATH"), "{err}");
}

#[cfg(unix)]
#[test]
fn claude_code_with_claude_runs_add_json() {
    let e = Env::new();
    let log = e.fake_claude();
    let b = e.brain("project/b.mnemo");
    let (ok, out, err) = e.run(&[
        "--client",
        "claude-code",
        "--scope",
        "local",
        "--name",
        "brain",
        "--yes",
        s(&b),
    ]);
    assert!(ok, "{err}");
    assert!(out.contains("claude mcp add-json brain"), "{out}");
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(&lines[1..4], &["mcp", "add-json", "brain"]);
    let entry: Value = serde_json::from_str(&lines[4]).unwrap();
    assert_eq!(entry["args"][2], "--shared");
    assert!(entry.get("env").is_none());
    assert_eq!(&lines[5..7], &["--scope", "local"]);
    // It ran in the project root, and wrote no file itself.
    assert!(lines[0].ends_with("project"), "{}", lines[0]);
    assert!(!e.p("project/.mcp.json").exists());
}

#[test]
fn claude_desktop_has_only_the_user_scope() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    // Inside a git work tree the default would be project, which Claude
    // Desktop doesn't have: it uses user.
    let (ok, out, err) = e.run(&["--client", "claude-desktop", "--yes", s(&b)]);
    assert!(ok, "{err}");
    assert!(out.contains("user scope"), "{out}");
    let path = if cfg!(target_os = "macos") {
        e.p("home/Library/Application Support/Claude/claude_desktop_config.json")
    } else if cfg!(windows) {
        e.p("appdata/Claude/claude_desktop_config.json")
    } else {
        e.p("home/.config/Claude/claude_desktop_config.json")
    };
    let entry = read_json(&path)["mcpServers"]["mnemo"].clone();
    assert!(entry.get("type").is_none());
    assert!(Path::new(entry["args"][3].as_str().unwrap()).is_absolute());
    let (ok, _, err) = e.run(&["--client", "claude-desktop", "--scope", "project", s(&b)]);
    assert!(!ok && err.contains("has no project scope"), "{err}");
    let (ok, _, err) = e.run(&["--client", "cursor", "--scope", "local", s(&b)]);
    assert!(!ok && err.contains("has no local scope"), "{err}");
}

#[test]
fn a_merge_keeps_other_servers_and_a_parse_error_writes_nothing() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    let cfg = e.p("project/.cursor/mcp.json");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    let other = r#"{"command": "other-server",   "args": ["--x"]}"#;
    std::fs::write(
        &cfg,
        format!("{{\n  \"note\": 1,\n  \"mcpServers\": {{\n    \"other\": {other}\n  }}\n}}\n"),
    )
    .unwrap();
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(ok, "{err}");
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        text.contains(other),
        "the other server's text is kept: {text}"
    );
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["note"], 1);
    assert_eq!(v["mcpServers"]["mnemo"]["args"][2], "--shared");

    std::fs::write(&cfg, "{ not json").unwrap();
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(!ok && err.contains("can't parse it"), "{err}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "{ not json");
}

#[test]
fn print_writes_nothing_and_env_values_are_masked() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    let cfg = e.p("project/.cursor/mcp.json");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    let old = r#"{"mcpServers": {"mnemo": {"command": "mnemo", "args": ["serve"], "env": {"MNEMO_PASSPHRASE": "hunter2", "OTHER": "s3cret"}}}}"#;
    std::fs::write(&cfg, old).unwrap();
    let (ok, out, err) = e.run(&["--client", "cursor", "--print", s(&b)]);
    assert!(ok, "{err}");
    assert!(out.contains("--shared"), "{out}");
    assert!(out.contains("MNEMO_PASSPHRASE"), "{out}");
    assert!(!out.contains("hunter2") && !out.contains("s3cret"), "{out}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), old, "--print wrote");

    // --yes never moves (or drops) a MNEMO_PASSPHRASE.
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(!ok && err.contains("--yes never moves it"), "{err}");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), old);
}

#[test]
fn only_its_own_entry_is_shown_never_another_servers_secrets() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    let cfg = e.p("project/.cursor/mcp.json");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    // Other servers' secrets in an argument, a URL's query and user-info, an
    // env value and a header; and an old mnemo entry with a passphrase flag.
    let old = r#"{
  "theme": "dark-secret-theme",
  "mcpServers": {
    "search": {"command": "npx", "args": ["search-server", "--api-key", "sk-live-arg-secret"]},
    "remote": {"url": "https://user:pw-in-url@example.com/sse?token=tok-in-query"},
    "db": {"command": "db", "env": {"DB_PASSWORD": "env-secret"}, "headers": {"Authorization": "Bearer hdr-secret"}},
    "mnemo": {"command": "mnemo", "args": ["serve", "--mcp", "--passphrase", "old-flag-secret", "b.mnemo"]}
  }
}"#;
    std::fs::write(&cfg, old).unwrap();
    let secrets = [
        "sk-live-arg-secret",
        "pw-in-url",
        "tok-in-query",
        "env-secret",
        "hdr-secret",
        "old-flag-secret",
        "dark-secret-theme",
        "search-server",
    ];
    // --print, and a run declined (not at a terminal, no --yes).
    for args in [
        vec!["--client", "cursor", "--print", s(&b)],
        vec!["--client", "cursor", s(&b)],
    ] {
        let (_, out, err) = e.run(&args);
        let all = format!("{out}{err}");
        for secret in secrets {
            assert!(!all.contains(secret), "{args:?} showed {secret:?}: {all}");
        }
        // Its own entry, the old one it replaces, and the count.
        assert!(out.contains("--shared"), "{out}");
        assert!(out.contains("- "), "the replaced entry: {out}");
        assert!(
            out.contains("(3 other servers in the file left unchanged)"),
            "{out}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            old,
            "{args:?} wrote"
        );
    }
}

#[test]
fn an_entry_without_a_secret_is_replaced_and_no_terminal_means_no_write() {
    let e = Env::new();
    let b = e.brain("project/b.mnemo");
    let cfg = e.p("project/.cursor/mcp.json");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, r#"{"mcpServers": {"mnemo": {"command": "old"}}}"#).unwrap();
    // Not at a terminal, without --yes: nothing written.
    let (ok, _, err) = e.run(&["--client", "cursor", s(&b)]);
    assert!(!ok && err.contains("not at a terminal"), "{err}");
    assert!(std::fs::read_to_string(&cfg).unwrap().contains("\"old\""));
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(ok, "{err}");
    project_rules(&read_json(&cfg)["mcpServers"]["mnemo"]);
}

#[test]
fn a_project_scope_refuses_a_brain_outside_the_project() {
    let e = Env::new();
    let b = e.brain("elsewhere/b.mnemo");
    let (ok, _, err) = e.run(&["--client", "cursor", "--scope", "project", "--yes", s(&b)]);
    assert!(!ok && err.contains("outside the project"), "{err}");
    assert!(!e.p("project/.cursor/mcp.json").exists());
}

#[test]
fn a_key_brain_not_in_the_keychain_says_so() {
    let e = Env::new();
    let b = e.p("project/k.mnemo");
    let key = Mnemo::generate_key();
    let cfg = MnemoConfig {
        dimensions: 2,
        ..Default::default()
    };
    Mnemo::create_with_key(&b, &key, cfg)
        .unwrap()
        .close()
        .unwrap();
    let (ok, _, err) = e.run(&["--client", "cursor", "--yes", s(&b)]);
    assert!(ok, "{err}");
    assert!(err.contains("mnemo unlock"), "{err}");
}

/// Start `serve --mcp <arg>` in `cwd` with `project` as `CLAUDE_PROJECT_DIR`
/// (when given), call `list`, and return the response and stderr.
fn serve_list(e: &Env, arg: &str, cwd: &Path, project: Option<&Path>) -> (Value, String) {
    use std::io::{BufRead, BufReader, Write};
    let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    c.args(["serve", "--mcp", arg]);
    for v in CLEARED {
        c.env_remove(v);
    }
    c.env_remove("CLAUDE_PROJECT_DIR");
    if let Some(p) = project {
        c.env("CLAUDE_PROJECT_DIR", p);
    }
    c.env("HOME", e.p("home"))
        .env("MNEMO_PASSPHRASE", "pw")
        .env("MNEMO_DEV_NO_KEYCHAIN", "1")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut call = |line: &str| -> Value {
        if writeln!(stdin, "{line}")
            .and_then(|_| stdin.flush())
            .is_err()
        {
            return Value::Null;
        }
        match stdout.next() {
            Some(Ok(l)) => serde_json::from_str(&l).unwrap(),
            _ => Value::Null,
        }
    };
    call(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}"#,
    );
    let r = call(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list","arguments":{}}}"#,
    );
    drop(stdin);
    let _ = child.wait();
    let mut err = String::new();
    std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
    (r, err)
}

/// What `mcp install` writes for Claude Code reaches the server as
/// `./<path>` (Claude Code doesn't expand `${CLAUDE_PROJECT_DIR}` itself);
/// the server resolves it against `CLAUDE_PROJECT_DIR`, from any working
/// directory.
#[test]
fn serve_resolves_a_relative_path_against_claude_project_dir() {
    let e = Env::new();
    e.brain("project/b.mnemo");
    let sub = e.p("project/deep/sub");
    std::fs::create_dir_all(&sub).unwrap();
    let project = std::fs::canonicalize(e.p("project")).unwrap();
    let (r, err) = serve_list(&e, "./b.mnemo", &sub, Some(&project));
    assert!(r["result"].is_object(), "{r} {err}");
    assert!(err.contains("relative to CLAUDE_PROJECT_DIR"), "{err}");
    assert!(!sub.join("b.mnemo").exists());
}

/// Without `CLAUDE_PROJECT_DIR`, the working directory, as before.
#[test]
fn serve_without_claude_project_dir_uses_the_working_directory() {
    let e = Env::new();
    e.brain("project/b.mnemo");
    let (r, err) = serve_list(&e, "./b.mnemo", &e.p("project"), None);
    assert!(r["result"].is_object(), "{r} {err}");
    assert!(!err.contains("CLAUDE_PROJECT_DIR"), "{err}");
}

/// A missing brain is an error, and the server never makes one: a wrong
/// directory can't produce a new, empty brain.
#[test]
fn serve_on_a_missing_brain_fails_and_creates_nothing() {
    let e = Env::new();
    let sub = e.p("project/sub");
    std::fs::create_dir_all(&sub).unwrap();
    let (r, err) = serve_list(&e, "./b.mnemo", &sub, None);
    assert!(r.is_null() || r["result"].is_null(), "{r}");
    assert!(err.contains("never creates one"), "{err}");
    assert!(!sub.join("b.mnemo").exists());
    let project = std::fs::canonicalize(e.p("project")).unwrap();
    let (_, err) = serve_list(&e, "./b.mnemo", &sub, Some(&project));
    assert!(err.contains("never creates one"), "{err}");
    assert!(!e.p("project/b.mnemo").exists());
}

/// v0.23.0 (v0230-2, REV-026.2/.3/.5): `mnemo mcp install` for Codex (TOML),
/// VS Code / Copilot (`.vscode/mcp.json` `servers` + `~/.copilot/mcp-config.json`),
/// Devin Desktop / Windsurf (`.devin/mcp_config*.json` + primary user dir + legacy
/// Windsurf fallback), and Gemini CLI (`.gemini/settings.json` / `~/.gemini/settings.json`).
#[test]
fn mcp_install_supports_codex_vscode_devin_and_gemini_cli() {
    // 1. Codex: project + user TOML preserving comments & [hooks.state].
    let e = Env::new();
    let b = e.brain("project/brains/b.mnemo");
    std::fs::create_dir_all(e.p("home/.codex")).unwrap();
    let user_toml = "# keep comment\n[hooks.state.\"x\"]\ntrusted_hash = \"sha256:abc\"\n";
    std::fs::write(e.p("home/.codex/config.toml"), user_toml).unwrap();

    let (ok, out, err) = e.run(&["--client", "codex", "--scope", "project", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    let proj_toml = std::fs::read_to_string(e.p("project/.codex/config.toml")).unwrap();
    assert!(proj_toml.contains("[mcp_servers.mnemo]"), "{proj_toml}");
    assert!(proj_toml.contains("command = \"mnemo\""), "{proj_toml}");
    assert!(
        proj_toml.contains("args = [\"serve\", \"--mcp\", \"--shared\", \"brains/b.mnemo\"]"),
        "{proj_toml}"
    );
    assert!(
        proj_toml.contains("startup_timeout_sec = 10"),
        "{proj_toml}"
    );
    assert!(proj_toml.contains("tool_timeout_sec = 60"), "{proj_toml}");

    let (ok, out, err) = e.run(&["--client", "codex", "--scope", "user", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    let user_after = std::fs::read_to_string(e.p("home/.codex/config.toml")).unwrap();
    assert!(user_after.contains("# keep comment"), "{user_after}");
    assert!(
        user_after.contains("trusted_hash = \"sha256:abc\""),
        "{user_after}"
    );
    assert!(user_after.contains("[mcp_servers.mnemo]"), "{user_after}");

    // 2. VS Code / Copilot: `.vscode/mcp.json` (`servers`, NO `.mcp.json` collision)
    //    and `~/.copilot/mcp-config.json` (`mcpServers`) for `--scope user`.
    let (ok, out, err) = e.run(&["--client", "copilot", "--scope", "project", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    assert!(
        !e.p("project/.mcp.json").exists(),
        "must not collide with .mcp.json"
    );
    let vs = read_json(&e.p("project/.vscode/mcp.json"));
    assert!(vs.get("mcpServers").is_none(), "{vs}");
    assert_eq!(vs["servers"]["mnemo"]["type"], "stdio");
    project_rules(&vs["servers"]["mnemo"]);
    assert_eq!(
        vs["servers"]["mnemo"]["args"][3],
        "${workspaceFolder}/brains/b.mnemo"
    );

    let (ok, out, err) = e.run(&["--client", "vscode", "--scope", "user", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    let copilot_user = read_json(&e.p("home/.copilot/mcp-config.json"));
    assert_eq!(copilot_user["mcpServers"]["mnemo"]["type"], "stdio");

    // 3. Devin / Windsurf: local (`.devin/mcp_config.local.json`), project
    //    (`.devin/mcp_config.json`), user primary, and legacy Windsurf fallback.
    let e_legacy = Env::new();
    let b_leg = e_legacy.brain("project/brains/b.mnemo");
    std::fs::create_dir_all(e_legacy.p("home/.codeium/windsurf")).unwrap();
    let (ok, out, err) = e_legacy.run(&[
        "--client",
        "windsurf",
        "--scope",
        "user",
        "--yes",
        s(&b_leg),
    ]);
    assert!(ok, "{out}\n{err}");
    assert!(e_legacy
        .p("home/.codeium/windsurf/mcp_config.json")
        .exists());

    let (ok, out, err) = e.run(&["--client", "devin", "--scope", "local", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    assert!(e.p("project/.devin/mcp_config.local.json").exists());
    let (ok, out, err) = e.run(&["--client", "devin", "--scope", "project", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    project_rules(&read_json(&e.p("project/.devin/mcp_config.json"))["mcpServers"]["mnemo"]);
    let (ok, out, err) = e.run(&["--client", "devin", "--scope", "user", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    let devin_user_path = if cfg!(windows) {
        e.p("appdata/devin/mcp_config.json")
    } else {
        e.p("home/.config/devin/mcp_config.json")
    };
    assert!(
        devin_user_path.exists(),
        "expected {}",
        devin_user_path.display()
    );

    // 4. Gemini CLI: `.gemini/settings.json` (project) and `~/.gemini/settings.json` (user).
    let (ok, out, err) = e.run(&[
        "--client",
        "gemini-cli",
        "--scope",
        "project",
        "--yes",
        s(&b),
    ]);
    assert!(ok, "{out}\n{err}");
    project_rules(&read_json(&e.p("project/.gemini/settings.json"))["mcpServers"]["mnemo"]);
    let (ok, out, err) = e.run(&["--client", "gemini-cli", "--scope", "user", "--yes", s(&b)]);
    assert!(ok, "{out}\n{err}");
    assert!(read_json(&e.p("home/.gemini/settings.json"))["mcpServers"]["mnemo"].is_object());
}

#[test]
fn t3code_install_user_scope_only_pathless_t3code_home_and_malformed_refusal() {
    let e = Env::new();
    let b = e.brain("project/mem.mnemo");

    // 1. User scope only: `--scope project` and `--scope local` are refused.
    for bad_scope in ["project", "local"] {
        let (ok, _, err) = e.run(&["--client", "t3code", "--scope", bad_scope, "--yes", s(&b)]);
        assert!(!ok, "t3code must refuse --scope {bad_scope}");
        assert!(
            err.contains("has no") && err.contains("it has: user"),
            "{err}"
        );
    }

    // 2. Writes canonical T3 `McpServerConfig` with strictly pathless args, preserving
    //    `projectSettingsOverrides` and other `mcpServers`, honoring `$T3CODE_HOME` and aliases.
    let custom_home = e.p("t3home");
    let settings = custom_home.join("userdata/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        "{\n  \"projectSettingsOverrides\": {\"p1\": {\"a\":   1}},\n  \"mcpServers\": {\"other\": {\"enabled\": true}}\n}\n",
    )
    .unwrap();

    for alias in ["t3", "t3-code", "t3code"] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
        for k in CLEARED {
            c.env_remove(k);
        }
        let o = c
            .env("HOME", e.p("home"))
            .env("USERPROFILE", e.p("home"))
            .env("APPDATA", e.p("appdata"))
            .env("T3CODE_HOME", &custom_home)
            .env("MNEMO_DEV_KEYSTORE", e.p("store"))
            .current_dir(e.p("project"))
            .stdin(Stdio::null())
            .args(["mcp", "install", "--client", alias, "--yes", s(&b)])
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "alias {alias} failed: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    let raw = std::fs::read_to_string(&settings).unwrap();
    assert!(
        raw.contains("{\"a\":   1}"),
        "unrelated key formatting changed:\n{raw}"
    );
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert!(v["mcpServers"]["other"].is_object());
    let mnemo = &v["mcpServers"]["mnemo"];
    assert_eq!(mnemo["enabled"], true);
    assert_eq!(mnemo["transport"]["type"], "stdio");
    assert_eq!(mnemo["transport"]["env"], serde_json::json!([]));
    assert!(Path::new(mnemo["transport"]["command"].as_str().unwrap()).is_absolute());
    let args: Vec<&str> = mnemo["transport"]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(args, vec!["serve", "--mcp", "--shared"]);

    // 3. Malformed JSON is refused without touching bytes.
    let broken = "{ invalid json";
    std::fs::write(&settings, broken).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_mnemo"));
    for k in CLEARED {
        c.env_remove(k);
    }
    let o = c
        .env("HOME", e.p("home"))
        .env("USERPROFILE", e.p("home"))
        .env("APPDATA", e.p("appdata"))
        .env("T3CODE_HOME", &custom_home)
        .env("MNEMO_DEV_KEYSTORE", e.p("store"))
        .current_dir(e.p("project"))
        .stdin(Stdio::null())
        .args(["mcp", "install", "--client", "t3code", "--yes", s(&b)])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("can't parse it"));
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), broken);
}
