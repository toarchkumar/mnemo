//! 12.3 step 3: `mnemo mcp install --client <name> <file>` (R-007.3).
//!
//! Adds this brain's MCP server to a client's config: always
//! `serve --mcp --shared`, never a secret, and in a project scope (a file
//! that's committed) no absolute path, `--embed-cmd` or key command.
//!
//! The clients, each checked against its vendor's documentation (fetched
//! 2026-11-14):
//! - **`claude-code`** (<https://code.claude.com/docs/en/mcp>):
//!   `claude mcp add-json <name> '<json>' --scope local|project|user`;
//!   project scope is `.mcp.json` at the project root (`mcpServers`), local
//!   and user are in `~/.claude.json`. `.mcp.json` expands `${VAR:-default}`
//!   in `args`, and Claude Code sets `CLAUDE_PROJECT_DIR` to the project root
//!   in the server's environment, so a project-relative path is
//!   `${CLAUDE_PROJECT_DIR:-.}/<path>`. Without `claude` on the PATH, only
//!   the project scope can be written (the file itself).
//! - **`cursor`** (<https://cursor.com/docs/context/mcp>): `.cursor/mcp.json`
//!   in the project, `~/.cursor/mcp.json` for the user (`mcpServers`, with
//!   `type`, `command`, `args`, `env`); `${workspaceFolder}` is the project
//!   root.
//! - **`claude-desktop`**
//!   (<https://modelcontextprotocol.io/docs/develop/connect-local-servers>):
//!   one per-user file, `~/Library/Application Support/Claude/` on macOS,
//!   `%APPDATA%\Claude\` on Windows, `~/.config/Claude/` on Linux,
//!   `claude_desktop_config.json` (`mcpServers`); paths must be absolute.
//!
//! - **`codex`** (v0.23.0, REV-026.2): `.codex/config.toml` (project/local)
//!   and `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`, user), edited
//!   via a strict section-scoped comment-preserving TOML block editor
//!   (`[mcp_servers.<name>]`, `startup_timeout_sec = 10`,
//!   `tool_timeout_sec = 60`). Never touches `[hooks.state]`.
//! - **`vscode`** (alias `copilot`, v0.23.0, REV-026.3): `.vscode/mcp.json`
//!   (root key `servers`, explicit `type: "stdio"`, avoiding `.mcp.json`
//!   collision with Claude Code) and `~/.copilot/mcp-config.json` (user,
//!   `mcpServers`).
//! - **`devin`** (alias `windsurf`, v0.23.0, REV-026.3):
//!   `.devin/mcp_config.local.json` (local), `.devin/mcp_config.json`
//!   (project), and `~/.config/devin/mcp_config.json`
//!   (`%APPDATA%\devin\mcp_config.json` on Windows; legacy
//!   `~/.codeium/windsurf/mcp_config.json` fallback only when `.devin/` and
//!   the primary user config dir are absent and the legacy dir exists).
//! - **`gemini-cli`** (v0.23.0, REV-026.5): `.gemini/settings.json`
//!   (project/local) and `~/.gemini/settings.json` (user), merging
//!   `mcpServers.<name>`.
//! - **`t3code`** (aliases `t3`, `t3-code`, v0.29.2, REV-040.1): user scope
//!   only, `${T3CODE_HOME:-~/.t3}/userdata/settings.json`, writing the
//!   canonical T3 `McpServerConfig` (`enabled`, `transport`) with strictly
//!   pathless `serve --mcp --shared` args so every T3 Code worktree resolves
//!   its own `<git-common-dir>/mnemo/project.mnemo`.

use std::path::{Path, PathBuf};

use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{json, Value};

/// A client `mcp install` knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Client {
    /// Claude Code.
    ClaudeCode,
    /// Cursor.
    Cursor,
    /// Claude Desktop.
    ClaudeDesktop,
    /// OpenAI Codex (v0.23.0, REV-026.2).
    Codex,
    /// VS Code / GitHub Copilot (v0.23.0, REV-026.3).
    #[value(alias = "copilot")]
    Vscode,
    /// Windsurf / Devin Desktop (v0.23.0, REV-026.3).
    #[value(alias = "windsurf")]
    Devin,
    /// Gemini CLI (v0.23.0, REV-026.5).
    GeminiCli,
    /// T3 Code (v0.29.2, REV-040.1).
    #[value(name = "t3code", alias = "t3", alias = "t3-code")]
    T3Code,
}

/// Where the entry goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// Committed with the project: no secret, no absolute path.
    Project,
    /// This project, for this user only (Claude Code).
    Local,
    /// Every project, for this user.
    User,
}

impl Scope {
    fn word(self) -> &'static str {
        match self {
            Scope::Project => "project",
            Scope::Local => "local",
            Scope::User => "user",
        }
    }
}

/// `mcp install`'s options.
pub struct Install {
    pub client: Client,
    pub file: String,
    /// 12.2: the path was left out, and `file` is the project brain. A
    /// project or local entry then names no path: the server finds the
    /// brain itself (`CLAUDE_PROJECT_DIR` for Claude Code, `-C
    /// ${workspaceFolder}` for Cursor).
    pub project: bool,
    pub scope: Option<Scope>,
    pub name: String,
    pub print: bool,
    pub yes: bool,
    /// v0.25.0 (`REV-029.1`, `REV-029.3`): repeatable `--attach` specs.
    /// Refused with `--scope project`.
    pub attach: Vec<String>,
}

fn client_name(c: Client) -> &'static str {
    match c {
        Client::ClaudeCode => "claude-code",
        Client::Cursor => "cursor",
        Client::ClaudeDesktop => "claude-desktop",
        Client::Codex => "codex",
        Client::Vscode => "vscode",
        Client::Devin => "devin",
        Client::GeminiCli => "gemini-cli",
        Client::T3Code => "t3code",
    }
}

fn scopes(c: Client) -> &'static [Scope] {
    match c {
        Client::ClaudeCode | Client::Codex | Client::Vscode | Client::Devin | Client::GeminiCli => {
            &[Scope::Project, Scope::Local, Scope::User]
        }
        Client::Cursor => &[Scope::Project, Scope::User],
        Client::ClaudeDesktop | Client::T3Code => &[Scope::User],
    }
}

/// The git work tree `start` is in: the nearest directory up from it with a
/// `.git` (a directory, or a worktree's file).
pub(super) fn git_root(start: &Path) -> Option<PathBuf> {
    let mut d = Some(start);
    while let Some(dir) = d {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        d = dir.parent();
    }
    None
}

pub(super) fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "can't find the home directory (HOME isn't set)".to_string())
}

/// Claude Desktop's config file on this OS.
fn desktop_config() -> Result<PathBuf, String> {
    if cfg!(target_os = "macos") {
        Ok(home()?.join("Library/Application Support/Claude/claude_desktop_config.json"))
    } else if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| "APPDATA isn't set".to_string())?;
        Ok(appdata.join("Claude").join("claude_desktop_config.json"))
    } else {
        Ok(home()?.join(".config/Claude/claude_desktop_config.json"))
    }
}

/// OpenAI Codex's user-scope config file (`$CODEX_HOME/config.toml` if set,
/// else `~/.codex/config.toml`).
pub(super) fn codex_user_dir(home_dir: &Path) -> PathBuf {
    if let Some(d) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(d)
    } else {
        home_dir.join(".codex")
    }
}

/// T3 Code's home directory (`$T3CODE_HOME` if set and non-empty, else `~/.t3`).
pub(super) fn t3code_home(home_dir: &Path) -> PathBuf {
    if let Some(d) = std::env::var_os("T3CODE_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(d)
    } else {
        home_dir.join(".t3")
    }
}

/// T3 Code's environment-wide settings file (`<t3-home>/userdata/settings.json`).
pub(super) fn t3code_settings_path(home_dir: &Path) -> PathBuf {
    t3code_home(home_dir).join("userdata").join("settings.json")
}

/// Devin Desktop's primary user config directory (`~/.config/devin` on
/// macOS/Linux, `%APPDATA%\devin` on Windows).
pub(super) fn devin_user_dir(home_dir: &Path) -> PathBuf {
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(appdata).join("devin");
        }
    }
    home_dir.join(".config").join("devin")
}

/// Devin Desktop's user-scope MCP config file, falling back to legacy
/// `~/.codeium/windsurf/mcp_config.json` ONLY when `.devin/` and the primary
/// user config dir are absent and the legacy dir exists (`REV-026.3`).
pub(super) fn devin_user_config(home_dir: &Path, project_root: Option<&Path>) -> PathBuf {
    let primary_dir = devin_user_dir(home_dir);
    let has_project_devin = project_root.is_some_and(|r| r.join(".devin").exists());
    if !has_project_devin && !primary_dir.exists() {
        let legacy_dir = home_dir.join(".codeium").join("windsurf");
        if legacy_dir.is_dir() {
            return legacy_dir.join("mcp_config.json");
        }
    }
    primary_dir.join("mcp_config.json")
}

/// An executable named `name` on the PATH.
pub(super) fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|d| {
        let p = d.join(name);
        let ok = std::fs::metadata(&p).is_ok_and(|m| m.is_file());
        #[cfg(windows)]
        let ok = ok || std::fs::metadata(p.with_extension("exe")).is_ok_and(|m| m.is_file());
        ok.then_some(p)
    })
}

/// How the target file stores its server map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigFormat {
    /// JSON object with a named root map (`"mcpServers"` or `"servers"`).
    Json(&'static str),
    /// OpenAI Codex TOML (`[mcp_servers.<name>]`).
    Toml,
}

/// What `run` decided: the entry, and where it goes.
struct Plan {
    scope: Scope,
    entry: Value,
    format: ConfigFormat,
    /// The config file to edit, or `None` when `claude mcp add-json` does it.
    file: Option<PathBuf>,
    /// The directory `claude` runs in (the project root), for its scopes.
    claude: Option<(PathBuf, PathBuf)>,
}

fn plan(o: &Install) -> Result<Plan, String> {
    let brain = std::fs::canonicalize(&o.file)
        .map_err(|e| format!("{}: {e} (mcp install needs an existing brain)", o.file))?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
    let root = git_root(&cwd);
    let allowed = scopes(o.client);
    let scope = match o.scope {
        Some(s) => s,
        // 12.2 step 5: the project brain is per user, so with the path left
        // out clients with a local scope default to local, and Cursor (which
        // has none) to its project file, listed in `.git/info/exclude`.
        None if o.project && root.is_some() => match o.client {
            Client::ClaudeCode
            | Client::Codex
            | Client::Vscode
            | Client::Devin
            | Client::GeminiCli => Scope::Local,
            Client::Cursor => Scope::Project,
            Client::ClaudeDesktop | Client::T3Code => Scope::User,
        },
        None => match &root {
            // The project brain is under the git common dir, which for a
            // linked worktree is outside its root.
            Some(r) if (o.project || brain.starts_with(r)) && allowed.contains(&Scope::Project) => {
                Scope::Project
            }
            _ => Scope::User,
        },
    };
    if !allowed.contains(&scope) {
        let names: Vec<&str> = allowed.iter().map(|s| s.word()).collect();
        return Err(format!(
            "{} has no {} scope (it has: {}); nothing was written",
            client_name(o.client),
            scope.word(),
            names.join(", ")
        ));
    }
    if scope != Scope::User && root.is_none() {
        return Err(format!(
            "the {} scope needs a git work tree, and {} isn't in one; use --scope user",
            scope.word(),
            cwd.display()
        ));
    }
    let mut parsed_attaches = Vec::with_capacity(o.attach.len());
    for raw in &o.attach {
        parsed_attaches.push(mnemo_engine::AttachSpec::parse(raw).map_err(|e| e.to_string())?);
    }
    if !parsed_attaches.is_empty() {
        if scope == Scope::Project {
            return Err(
                "`mnemo mcp install --attach` cannot be used with `--scope project` because \
                 attached paths are machine-local and must never leak into committed repository \
                 configs; use `--scope local` (or `--scope user`) or set `MNEMO_ATTACH` in your \
                 environment"
                    .into(),
            );
        }
        mnemo_engine::AttachSpec::validate_list(&parsed_attaches, Some(&brain))
            .map_err(|e| e.to_string())?;
    }
    // The command and the path. In a project scope (committed), `mnemo`
    // from the PATH and a path relative to the project root; otherwise
    // absolute, since a GUI client doesn't get the shell's PATH.
    //
    // 12.2: with the path left out, a project or local entry names no path
    // at all, and the server finds the project brain from where the client
    // starts it. A user scope (every project) keeps the absolute path.
    let (command, brain_arg) = if o.client == Client::T3Code {
        // Environment-wide settings.json: ALWAYS use the running binary's
        // absolute path (Electron GUI launches may omit ~/.local/bin from PATH)
        // and STRICTLY pathless args — never `-C <repo>` or a repo `.mnemo`
        // path, otherwise other T3 Code projects would write to the wrong brain.
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map(super::project::plain)
            .map_err(|e| format!("can't find this mnemo's path: {e}"))?;
        (exe.to_string_lossy().into_owned(), None)
    } else if o.project && scope != Scope::User {
        let command = if scope == Scope::Project {
            "mnemo".to_string()
        } else {
            std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .map(super::project::plain)
                .map_err(|e| format!("can't find this mnemo's path: {e}"))?
                .to_string_lossy()
                .into_owned()
        };
        (command, None)
    } else if scope == Scope::Project {
        let root = root.as_ref().unwrap();
        let rel = brain.strip_prefix(root).map_err(|_| {
            format!(
                "{} is outside the project ({}), so a project-scoped config can't name it; \
                 use --scope user",
                brain.display(),
                root.display()
            )
        })?;
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let arg = match o.client {
            Client::ClaudeCode => format!("${{CLAUDE_PROJECT_DIR:-.}}/{rel}"),
            Client::Cursor | Client::Vscode => format!("${{workspaceFolder}}/{rel}"),
            Client::Codex | Client::Devin | Client::GeminiCli => rel,
            Client::ClaudeDesktop | Client::T3Code => unreachable!("no project scope"),
        };
        ("mnemo".to_string(), Some(arg))
    } else {
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .map(super::project::plain)
            .map_err(|e| format!("can't find this mnemo's path: {e}"))?;
        let brain_plain = super::project::plain(brain.clone());
        (
            exe.to_string_lossy().into_owned(),
            Some(brain_plain.to_string_lossy().into_owned()),
        )
    };
    let mut args: Vec<String> = Vec::new();
    if brain_arg.is_none() {
        match o.client {
            Client::Cursor | Client::Vscode => {
                // Cursor and VS Code expand `${workspaceFolder}` to the folder
                // that holds `.cursor/mcp.json` or `.vscode/mcp.json`.
                args.extend(["-C".to_string(), "${workspaceFolder}".to_string()]);
            }
            Client::Codex | Client::Devin | Client::GeminiCli if scope == Scope::Local => {
                let r = super::project::plain(root.clone().unwrap());
                args.extend(["-C".to_string(), r.to_string_lossy().into_owned()]);
            }
            _ => {}
        }
    }
    args.extend(["serve", "--mcp", "--shared"].map(String::from));
    for spec in &parsed_attaches {
        args.push("--attach".into());
        args.push(format!(
            "{}:{}:{}",
            spec.alias,
            super::project::plain(spec.path.clone()).display(),
            spec.mode.as_str()
        ));
    }
    args.extend(brain_arg);
    let mut entry = if o.client == Client::T3Code {
        json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": command,
                "args": args,
                "env": [],
            },
        })
    } else {
        json!({
            "command": command,
            "args": args,
        })
    };
    match o.client {
        Client::ClaudeDesktop | Client::T3Code => {}
        Client::Codex => {
            entry["startup_timeout_sec"] = json!(10);
            entry["tool_timeout_sec"] = json!(60);
        }
        Client::ClaudeCode
        | Client::Cursor
        | Client::Vscode
        | Client::Devin
        | Client::GeminiCli => {
            entry["type"] = json!("stdio");
        }
    }
    check_rules(&entry, scope)?;
    let (file, claude, format) = match (o.client, scope) {
        (Client::ClaudeCode, s) => match on_path("claude") {
            Some(c) => (
                None,
                Some((c, root.clone().unwrap_or(cwd.clone()))),
                ConfigFormat::Json("mcpServers"),
            ),
            None if s == Scope::Project => (
                Some(root.clone().unwrap().join(".mcp.json")),
                None,
                ConfigFormat::Json("mcpServers"),
            ),
            None => {
                return Err(format!(
                    "Claude Code's {} scope lives in ~/.claude.json, which only the `claude` CLI \
                     writes, and `claude` isn't on the PATH; use --scope project, or install \
                     Claude Code",
                    s.word()
                ))
            }
        },
        (Client::Cursor, Scope::Project) => (
            Some(root.clone().unwrap().join(".cursor").join("mcp.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::Cursor, _) => (
            Some(home()?.join(".cursor").join("mcp.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::ClaudeDesktop, _) => (
            Some(desktop_config()?),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::Codex, Scope::User) => (
            Some(codex_user_dir(&home()?).join("config.toml")),
            None,
            ConfigFormat::Toml,
        ),
        (Client::Codex, _) => (
            Some(root.clone().unwrap().join(".codex").join("config.toml")),
            None,
            ConfigFormat::Toml,
        ),
        (Client::Vscode, Scope::User) => (
            Some(home()?.join(".copilot").join("mcp-config.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::Vscode, _) => (
            Some(root.clone().unwrap().join(".vscode").join("mcp.json")),
            None,
            ConfigFormat::Json("servers"),
        ),
        (Client::Devin, Scope::Local) => (
            Some(
                root.clone()
                    .unwrap()
                    .join(".devin")
                    .join("mcp_config.local.json"),
            ),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::Devin, Scope::Project) => (
            Some(root.clone().unwrap().join(".devin").join("mcp_config.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::Devin, Scope::User) => (
            Some(devin_user_config(&home()?, root.as_deref())),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::GeminiCli, Scope::User) => (
            Some(home()?.join(".gemini").join("settings.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::GeminiCli, _) => (
            Some(root.clone().unwrap().join(".gemini").join("settings.json")),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
        (Client::T3Code, _) => (
            Some(t3code_settings_path(&home()?)),
            None,
            ConfigFormat::Json("mcpServers"),
        ),
    };
    // RB-025.4: refuse writing machine-local `--attach` paths into an already
    // git-tracked MCP config file (even under `--scope local`).
    if !parsed_attaches.is_empty() {
        if let (Some(ref r), Some(ref f)) = (&root, &file) {
            if f.starts_with(r) && super::project::tracked(r, f) {
                return Err(format!(
                    "{} is git-tracked: refusing to write machine-local `--attach` paths into a \
                     committed MCP config; set `MNEMO_ATTACH` in your environment or use a \
                     local-only config (such as Claude Code `--scope local` / `--scope user` or \
                     `.devin/mcp_config.local.json`)",
                    f.display()
                ));
            }
        }
    }
    Ok(Plan {
        scope,
        entry,
        format,
        file,
        claude,
    })
}

/// The rules for everything `mcp install` writes (12.3 step 3): always
/// `--shared`, no secret, and in a project scope no absolute path,
/// `--embed-cmd` or key command.
fn check_rules(entry: &Value, scope: Scope) -> Result<(), String> {
    let is_t3 = entry.get("transport").is_some_and(Value::is_object);
    let target = entry
        .get("transport")
        .filter(|v| v.is_object())
        .unwrap_or(entry);
    let args: Vec<&str> = target["args"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !args.contains(&"--shared") {
        return Err("internal: an entry without --shared".into());
    }
    if entry.get("env").is_some() {
        return Err("internal: an entry with an environment".into());
    }
    if is_t3 {
        if let Some(env_val) = target.get("env") {
            if !env_val.as_array().is_some_and(|a| a.is_empty()) {
                return Err("internal: a T3 Code entry with non-empty transport.env".into());
            }
        }
        // Environment-wide T3 Code settings.json MUST stay strictly pathless
        // (no `-C <repo>` and no positional `.mnemo` brain path).
        let mut i = 0;
        while i < args.len() {
            let a = args[i];
            if a == "--attach" {
                i += 2;
                continue;
            }
            if a.starts_with("--attach=") {
                i += 1;
                continue;
            }
            if a == "-C" || a.starts_with("-C=") {
                return Err("internal: -C in environment-wide T3 Code settings.json".into());
            }
            if a.ends_with(".mnemo") {
                return Err(
                    "internal: repo-specific .mnemo path in environment-wide T3 Code settings.json"
                        .into(),
                );
            }
            i += 1;
        }
    }
    if scope == Scope::Project {
        let cmd = target["command"].as_str().unwrap_or("");
        let absolute = |s: &str| Path::new(s).is_absolute() || s.starts_with('~');
        if absolute(cmd) || args.iter().any(|a| absolute(a)) {
            return Err("internal: an absolute path in a project scope".into());
        }
        if args
            .iter()
            .any(|a| a.contains("embed-cmd") || a.contains("KEY_COMMAND"))
        {
            return Err("internal: an embedder or key command in a project scope".into());
        }
        if args
            .iter()
            .any(|a| *a == "--attach" || a.starts_with("--attach="))
        {
            return Err("internal: --attach in a project scope".into());
        }
    }
    Ok(())
}

// --- An order-keeping JSON object --------------------------------------------

/// A JSON object's members in their order, each value as its original text.
pub(super) struct Ordered(pub(super) Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Ordered, A::Error> {
                let mut v = Vec::new();
                while let Some((k, val)) = m.next_entry::<String, Box<RawValue>>()? {
                    v.push((k, val));
                }
                Ok(Ordered(v))
            }
        }
        d.deserialize_map(V)
    }
}

/// Write `members` as an object at `depth` (two spaces a level); each value's
/// own text is kept as it was.
pub(super) fn write_object(members: &[(String, String)], depth: usize) -> String {
    if members.is_empty() {
        return "{}".into();
    }
    let pad = "  ".repeat(depth + 1);
    let body: Vec<String> = members
        .iter()
        .map(|(k, v)| format!("{pad}{}: {v}", Value::String(k.clone())))
        .collect();
    format!("{{\n{}\n{}}}", body.join(",\n"), "  ".repeat(depth))
}

/// `entry` pretty-printed for `depth`.
pub(super) fn pretty_at(entry: &Value, depth: usize) -> String {
    let text = serde_json::to_string_pretty(entry).unwrap();
    let pad = "  ".repeat(depth);
    text.lines()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                l.to_string()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The config's new text: `entry` under `<root_key>.<name>` (`"mcpServers"` or
/// VS Code's `"servers"`), everything else as it was.
pub(super) fn merged_under(
    old: &str,
    root_key: &str,
    name: &str,
    entry: &Value,
) -> Result<(String, Option<Value>), String> {
    let top: Ordered = if old.trim().is_empty() {
        Ordered(Vec::new())
    } else {
        serde_json::from_str(old)
            .map_err(|e| format!("can't parse it ({e}); nothing was written"))?
    };
    let mut members: Vec<(String, String)> = Vec::new();
    let mut found_servers = false;
    let mut previous = None;
    for (k, v) in top.0 {
        if k == root_key {
            found_servers = true;
            let servers: Ordered = serde_json::from_str(v.get()).map_err(|e| {
                format!("its {root_key} isn't an object ({e}); nothing was written")
            })?;
            let mut inner: Vec<(String, String)> = Vec::new();
            let mut replaced = false;
            for (sk, sv) in servers.0 {
                if sk == name {
                    previous = serde_json::from_str(sv.get()).ok();
                    inner.push((sk, pretty_at(entry, 2)));
                    replaced = true;
                } else {
                    inner.push((sk, sv.get().to_string()));
                }
            }
            if !replaced {
                inner.push((name.to_string(), pretty_at(entry, 2)));
            }
            members.push((k, write_object(&inner, 1)));
        } else {
            members.push((k, v.get().to_string()));
        }
    }
    if !found_servers {
        let inner = vec![(name.to_string(), pretty_at(entry, 2))];
        members.push((root_key.into(), write_object(&inner, 1)));
    }
    let text = format!("{}\n", write_object(&members, 0));
    serde_json::from_str::<Value>(&text)
        .map_err(|e| format!("internal: the merge isn't JSON ({e})"))?;
    Ok((text, previous))
}

// --- Strict section-scoped comment-preserving TOML block editor (REV-026.2) ---

/// Zero-dependency, section-scoped, comment-preserving TOML block editor for
/// OpenAI Codex `[mcp_servers.<name>]` sections. Never touches unrelated
/// tables, comments, or `[hooks.state]` trust entries.
pub(super) mod toml_mcp {
    use serde_json::{json, Value};

    /// A parsed `[table]` or `[[array]]` header line in a TOML document.
    #[derive(Debug, Clone)]
    struct Header {
        line_idx: usize,
        segments: Vec<String>,
    }

    /// Parse dotted TOML table header segments, respecting basic (`"..."`) and
    /// literal (`'...'`) quoted keys.
    fn parse_header_segments(raw: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        let bytes = raw.as_bytes();
        let mut i = 0;
        let len = bytes.len();
        loop {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                return Err("empty segment in TOML table header".into());
            }
            let seg = if bytes[i] == b'"' {
                let (s, next) = parse_basic_string(raw, i)?;
                i = next;
                s
            } else if bytes[i] == b'\'' {
                let (s, next) = parse_literal_string(raw, i)?;
                i = next;
                s
            } else {
                let start = i;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'-'))
                {
                    i += 1;
                }
                if i == start {
                    return Err(format!("invalid TOML table key near {:?}", &raw[i..]));
                }
                raw[start..i].to_string()
            };
            out.push(seg);
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }
            if bytes[i] != b'.' {
                return Err(format!(
                    "unexpected character in TOML table header near {:?}",
                    &raw[i..]
                ));
            }
            i += 1;
        }
        Ok(out)
    }

    /// Strip a trailing `# comment` outside quoted strings on a single line.
    fn strip_comment(line: &str) -> &str {
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_basic = false;
        let mut in_lit = false;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if in_basic => i += 2,
                b'"' if !in_lit => {
                    in_basic = !in_basic;
                    i += 1;
                }
                b'\'' if !in_basic => {
                    in_lit = !in_lit;
                    i += 1;
                }
                b'#' if !in_basic && !in_lit => return &line[..i],
                _ => i += 1,
            }
        }
        line
    }

    /// Scan table headers across lines, tracking multi-line `"""` / `'''`
    /// strings as well as `[...]` / `{...}` nesting outside strings/comments
    /// so bracketed text inside a multiline string or multiline array is never
    /// treated as a table header. Uses byte-slice matching (`&[u8]`) so indices
    /// never slice `&str` across non-ASCII UTF-8 char boundaries.
    fn scan_headers(lines: &[&str]) -> Result<Vec<Header>, String> {
        let mut headers = Vec::new();
        let mut ml: Option<&'static [u8]> = None;
        let mut bracket_depth: usize = 0;
        let mut brace_depth: usize = 0;
        for (idx, &raw_line) in lines.iter().enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if ml.is_none() && bracket_depth == 0 && brace_depth == 0 {
                let trimmed = strip_comment(line).trim();
                if trimmed.starts_with('[') {
                    let inner = if let Some(rest) = trimmed
                        .strip_prefix("[[")
                        .and_then(|r| r.strip_suffix("]]"))
                    {
                        rest.trim()
                    } else if let Some(rest) =
                        trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
                    {
                        rest.trim()
                    } else {
                        return Err(format!("line {}: malformed TOML table header", idx + 1));
                    };
                    let segments = parse_header_segments(inner)
                        .map_err(|e| format!("line {}: {e}", idx + 1))?;
                    headers.push(Header {
                        line_idx: idx,
                        segments,
                    });
                    continue;
                }
            }
            // Update multi-line string delimiter and bracket/brace depth across this line.
            let bytes = line.as_bytes();
            let mut i = 0;
            let mut in_basic = false;
            let mut in_lit = false;
            while i < bytes.len() {
                if let Some(delim) = ml {
                    if delim == b"\"\"\"" && bytes[i] == b'\\' {
                        i += if i + 1 < bytes.len() { 2 } else { 1 };
                        continue;
                    }
                    if bytes[i..].starts_with(delim) {
                        ml = None;
                        i += 3;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                if !in_basic && !in_lit && bytes[i] == b'#' {
                    break;
                }
                if !in_lit && !in_basic && bytes[i..].starts_with(b"\"\"\"") {
                    ml = Some(b"\"\"\"");
                    i += 3;
                    continue;
                }
                if !in_basic && !in_lit && bytes[i..].starts_with(b"'''") {
                    ml = Some(b"'''");
                    i += 3;
                    continue;
                }
                match bytes[i] {
                    b'\\' if in_basic => {
                        i += if i + 1 < bytes.len() { 2 } else { 1 };
                    }
                    b'"' if !in_lit => {
                        in_basic = !in_basic;
                        i += 1;
                    }
                    b'\'' if !in_basic => {
                        in_lit = !in_lit;
                        i += 1;
                    }
                    b'[' if !in_basic && !in_lit => {
                        bracket_depth += 1;
                        i += 1;
                    }
                    b']' if !in_basic && !in_lit => {
                        bracket_depth = bracket_depth.saturating_sub(1);
                        i += 1;
                    }
                    b'{' if !in_basic && !in_lit => {
                        brace_depth += 1;
                        i += 1;
                    }
                    b'}' if !in_basic && !in_lit => {
                        brace_depth = brace_depth.saturating_sub(1);
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
        }
        if ml.is_some() {
            return Err("unclosed multi-line string in TOML".into());
        }
        Ok(headers)
    }

    fn parse_basic_string(s: &str, start: usize) -> Result<(String, usize), String> {
        if s.as_bytes().get(start) != Some(&b'"') {
            return Err("expected '\"'".into());
        }
        let mut out = String::new();
        let rest = &s[start + 1..];
        let mut chars = rest.char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '"' => return Ok((out, start + 1 + idx + 1)),
                '\\' => {
                    let (_, esc) = chars.next().ok_or("unterminated TOML escape")?;
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000C}'),
                        'u' | 'U' => {
                            let n = if esc == 'u' { 4 } else { 8 };
                            let mut hex = String::with_capacity(n);
                            for _ in 0..n {
                                let (_, h) = chars
                                    .next()
                                    .ok_or("unterminated Unicode escape in TOML string")?;
                                hex.push(h);
                            }
                            let code = u32::from_str_radix(&hex, 16)
                                .map_err(|_| format!("invalid Unicode escape \\{esc}{hex}"))?;
                            let decoded = char::from_u32(code)
                                .ok_or_else(|| format!("invalid Unicode scalar \\{esc}{hex}"))?;
                            out.push(decoded);
                        }
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                other => out.push(other),
            }
        }
        Err("unterminated TOML basic string".into())
    }

    fn parse_literal_string(s: &str, start: usize) -> Result<(String, usize), String> {
        if s.as_bytes().get(start) != Some(&b'\'') {
            return Err("expected '\''".into());
        }
        let rest = &s[start + 1..];
        let end = rest.find('\'').ok_or("unterminated TOML literal string")?;
        Ok((rest[..end].to_string(), start + 1 + end + 1))
    }

    fn parse_toml_string(raw: &str) -> Result<String, String> {
        let t = raw.trim();
        let (s, end) = if t.starts_with('"') {
            parse_basic_string(t, 0)?
        } else if t.starts_with('\'') {
            parse_literal_string(t, 0)?
        } else {
            return Err(format!("expected TOML string, got {t:?}"));
        };
        if !t[end..].trim().is_empty() {
            return Err(format!(
                "trailing characters after TOML string: {:?}",
                &t[end..]
            ));
        }
        Ok(s)
    }

    fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
        let t = raw.trim();
        let inner = t
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .ok_or_else(|| format!("expected TOML array, got {t:?}"))?;
        let mut out = Vec::new();
        let bytes = inner.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b'#' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            let (s, next) = if bytes[i] == b'"' {
                parse_basic_string(inner, i)?
            } else if bytes[i] == b'\'' {
                parse_literal_string(inner, i)?
            } else {
                return Err(format!(
                    "expected string element in TOML array near {:?}",
                    &inner[i..]
                ));
            };
            out.push(s);
            i = next;
        }
        Ok(out)
    }

    fn escape_basic(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn format_key(k: &str) -> String {
        if !k.is_empty()
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            k.to_string()
        } else {
            escape_basic(k)
        }
    }

    fn is_target_section(seg: &[String], name: &str) -> bool {
        seg.len() >= 2 && seg[0] == "mcp_servers" && seg[1] == name
    }

    /// Compute the exclusive end line of a section's OWN body (`start..next`),
    /// leaving contiguous `# comment` lines immediately preceding the next
    /// table header (and the blank-line separator above them) intact for that
    /// next table, without walking back past a blank-line boundary into
    /// comments or multiline strings belonging to this section.
    fn own_body_end(lines: &[&str], start: usize, next: usize, has_next: bool) -> usize {
        if !has_next {
            let mut end = next;
            while end > start + 1 && lines[end - 1].trim().is_empty() {
                end -= 1;
            }
            return end;
        }
        let mut end = next;
        // First walk back over contiguous `#` comment lines directly attached to `next`.
        while end > start + 1 && lines[end - 1].trim().starts_with('#') {
            end -= 1;
        }
        // Then walk back over the blank-line separator immediately before those
        // comments / `next`, stopping at the first non-blank line so we never
        // cross a blank line back into this section's own comments/body.
        while end > start + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        end
    }

    /// Render a `[mcp_servers.<name>]` TOML block from a JSON entry.
    pub fn render_section(name: &str, entry: &Value) -> Result<String, String> {
        let cmd = entry
            .get("command")
            .and_then(Value::as_str)
            .ok_or("internal: codex entry missing command")?;
        let args: Vec<&str> = entry
            .get("args")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .ok_or("internal: codex entry missing args")?;
        let startup = entry
            .get("startup_timeout_sec")
            .and_then(Value::as_u64)
            .unwrap_or(10);
        let tool = entry
            .get("tool_timeout_sec")
            .and_then(Value::as_u64)
            .unwrap_or(60);
        let args_toml = args
            .iter()
            .map(|a| escape_basic(a))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(format!(
            "[mcp_servers.{}]\ncommand = {}\nargs = [{}]\nstartup_timeout_sec = {}\ntool_timeout_sec = {}",
            format_key(name),
            escape_basic(cmd),
            args_toml,
            startup,
            tool
        ))
    }

    /// Read `[mcp_servers.<name>]` (and note any sub-tables like `.env`) into a
    /// JSON `Value` matching the shape `same_server` and `shown_change` expect.
    pub fn read_server(old: &str, name: &str) -> Result<Option<Value>, String> {
        let lines: Vec<&str> = old.lines().collect();
        let headers = scan_headers(&lines)?;
        // Refuse top-level `mcp_servers.<name> = ...` or `mcp_servers.<name>.* = ...`
        // before the first table header so appending `[mcp_servers.<name>]` never
        // produces a duplicate-table TOML error.
        let first_hdr = headers.first().map_or(lines.len(), |h| h.line_idx);
        for &raw in &lines[..first_hdr] {
            let t = strip_comment(raw).trim();
            if let Some((k, _)) = t.split_once('=') {
                if let Ok(segs) = parse_header_segments(k.trim()) {
                    if segs.len() >= 2 && segs[0] == "mcp_servers" && segs[1] == name {
                        return Err(format!(
                            "dotted/inline mcp_servers.{name} entry at top level; edit it by hand"
                        ));
                    }
                }
            }
        }
        // Refuse inline `<name> = { ... }` or dotted `<name>.* = ...` under
        // `[mcp_servers]` so we never duplicate a hand-written entry.
        for (i, h) in headers.iter().enumerate() {
            if h.segments.len() == 1 && h.segments[0] == "mcp_servers" {
                let next = headers.get(i + 1).map_or(lines.len(), |n| n.line_idx);
                for &raw in &lines[h.line_idx + 1..next] {
                    let t = strip_comment(raw).trim();
                    if let Some((k, _)) = t.split_once('=') {
                        if let Ok(segs) = parse_header_segments(k.trim()) {
                            if segs.first().map(String::as_str) == Some(name) {
                                return Err(format!(
                                    "inline/dotted mcp_servers.{name} entry in [mcp_servers]; edit it by hand"
                                ));
                            }
                        }
                    }
                }
            }
        }
        let mut map = serde_json::Map::new();
        let mut found = false;
        for (i, h) in headers.iter().enumerate() {
            if !is_target_section(&h.segments, name) {
                continue;
            }
            found = true;
            let next = headers.get(i + 1).map_or(lines.len(), |n| n.line_idx);
            if h.segments.len() > 2 {
                // Sub-table such as `[mcp_servers.mnemo.env]`.
                let sub = &h.segments[2];
                let mut sub_obj = serde_json::Map::new();
                for &raw in &lines[h.line_idx + 1..next] {
                    let t = strip_comment(raw).trim();
                    if let Some((k, v)) = t.split_once('=') {
                        let k = k.trim().trim_matches('"').trim_matches('\'').to_string();
                        let val = parse_toml_string(v)
                            .map(Value::String)
                            .unwrap_or_else(|_| Value::String(v.trim().to_string()));
                        sub_obj.insert(k, val);
                    }
                }
                map.insert(sub.clone(), Value::Object(sub_obj));
                continue;
            }
            let mut idx = h.line_idx + 1;
            while idx < next {
                let t = strip_comment(lines[idx]).trim();
                if t.is_empty() {
                    idx += 1;
                    continue;
                }
                let Some((k, v_first)) = t.split_once('=') else {
                    idx += 1;
                    continue;
                };
                let key = k.trim().trim_matches('"').trim_matches('\'').to_string();
                let mut val_text = v_first.trim().to_string();
                // Support multi-line arrays like `args = [\n  "serve",\n]`.
                if val_text.starts_with('[') && !val_text.ends_with(']') {
                    while idx + 1 < next {
                        idx += 1;
                        let cont = strip_comment(lines[idx]).trim();
                        val_text.push('\n');
                        val_text.push_str(cont);
                        if cont.ends_with(']') {
                            break;
                        }
                    }
                }
                let parsed = match key.as_str() {
                    "command" => Value::String(parse_toml_string(&val_text)?),
                    "args" => Value::Array(
                        parse_toml_string_array(&val_text)?
                            .into_iter()
                            .map(Value::String)
                            .collect(),
                    ),
                    "startup_timeout_sec" | "tool_timeout_sec" => {
                        let n: u64 = val_text
                            .trim()
                            .replace('_', "")
                            .parse()
                            .map_err(|_| format!("invalid integer for {key}: {val_text:?}"))?;
                        json!(n)
                    }
                    _ => {
                        if let Ok(s) = parse_toml_string(&val_text) {
                            Value::String(s)
                        } else if let Ok(n) = val_text.trim().parse::<i64>() {
                            json!(n)
                        } else if val_text.trim() == "true" {
                            json!(true)
                        } else if val_text.trim() == "false" {
                            json!(false)
                        } else {
                            Value::String(val_text)
                        }
                    }
                };
                map.insert(key, parsed);
                idx += 1;
            }
        }
        Ok(found.then_some(Value::Object(map)))
    }

    /// Replace or insert `[mcp_servers.<name>]` in `old`, preserving all
    /// comments, formatting, and unrelated tables verbatim.
    pub fn merge_server(
        old: &str,
        name: &str,
        entry: &Value,
    ) -> Result<(String, Option<Value>), String> {
        let previous = read_server(old, name)?;
        let rendered = render_section(name, entry)?;
        if old.trim().is_empty() {
            return Ok((format!("{rendered}\n"), previous));
        }
        let lines: Vec<&str> = old.lines().collect();
        let headers = scan_headers(&lines)?;
        // Collect spans of `[mcp_servers.<name>]` and any sub-tables `[mcp_servers.<name>.*]`.
        let mut target_spans: Vec<(usize, usize)> = Vec::new();
        for (i, h) in headers.iter().enumerate() {
            if is_target_section(&h.segments, name) {
                let has_next = i + 1 < headers.len();
                let next = headers.get(i + 1).map_or(lines.len(), |n| n.line_idx);
                let end = own_body_end(&lines, h.line_idx, next, has_next);
                target_spans.push((h.line_idx, end));
            }
        }
        if target_spans.is_empty() {
            let trimmed_end = old.trim_end_matches(['\r', '\n']);
            let text = format!("{trimmed_end}\n\n{rendered}\n");
            let check: Vec<&str> = text.lines().collect();
            scan_headers(&check)
                .map_err(|e| format!("internal: merged TOML validation failed: {e}"))?;
            return Ok((text, previous));
        }
        let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 8);
        let mut inserted = false;
        let mut i = 0;
        while i < lines.len() {
            if let Some(&(_, end)) = target_spans.iter().find(|&&(s, _)| s == i) {
                if !inserted {
                    for l in rendered.lines() {
                        out_lines.push(l.to_string());
                    }
                    inserted = true;
                } else {
                    // Drop any extra blank separator immediately before a removed sub-table.
                    while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
                        out_lines.pop();
                    }
                }
                i = end;
            } else {
                out_lines.push(lines[i].strip_suffix('\r').unwrap_or(lines[i]).to_string());
                i += 1;
            }
        }
        let mut text = out_lines.join("\n");
        if !text.ends_with('\n') {
            text.push('\n');
        }
        let check: Vec<&str> = text.lines().collect();
        scan_headers(&check)
            .map_err(|e| format!("internal: merged TOML validation failed: {e}"))?;
        Ok((text, previous))
    }

    /// Remove `[mcp_servers.<name>]` (and any `[mcp_servers.<name>.*]`
    /// sub-tables) from `old`, preserving all comments and unrelated tables.
    /// Returns `""` when nothing remains.
    pub fn remove_server(old: &str, name: &str) -> Result<String, String> {
        let lines: Vec<&str> = old.lines().collect();
        let headers = scan_headers(&lines)?;
        let mut target_spans: Vec<(usize, usize)> = Vec::new();
        for (i, h) in headers.iter().enumerate() {
            if is_target_section(&h.segments, name) {
                let has_next = i + 1 < headers.len();
                let next = headers.get(i + 1).map_or(lines.len(), |n| n.line_idx);
                let end = own_body_end(&lines, h.line_idx, next, has_next);
                target_spans.push((h.line_idx, end));
            }
        }
        if target_spans.is_empty() {
            return Ok(old.to_string());
        }
        let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
        let mut i = 0;
        while i < lines.len() {
            if let Some(&(_, mut end)) = target_spans.iter().find(|&&(s, _)| s == i) {
                // Avoid double blank lines around the removed block.
                if out_lines.is_empty() {
                    while end < lines.len() && lines[end].trim().is_empty() {
                        end += 1;
                    }
                } else if out_lines.last().is_some_and(|l| l.trim().is_empty())
                    && (end >= lines.len() || lines[end].trim().is_empty())
                {
                    out_lines.pop();
                }
                i = end;
            } else {
                out_lines.push(lines[i].strip_suffix('\r').unwrap_or(lines[i]).to_string());
                i += 1;
            }
        }
        while out_lines.last().is_some_and(|l| l.trim().is_empty()) {
            out_lines.pop();
        }
        if out_lines.is_empty() {
            Ok(String::new())
        } else {
            let text = format!("{}\n", out_lines.join("\n"));
            let check: Vec<&str> = text.lines().collect();
            scan_headers(&check)
                .map_err(|e| format!("internal: merged TOML validation failed: {e}"))?;
            Ok(text)
        }
    }

    /// Count distinct `[mcp_servers.<other>]` tables where `<other> != name`.
    pub fn count_other_servers(old: &str, name: &str) -> usize {
        let lines: Vec<&str> = old.lines().collect();
        let Ok(headers) = scan_headers(&lines) else {
            return 0;
        };
        let mut names: Vec<&str> = headers
            .iter()
            .filter(|h| h.segments.len() >= 2 && h.segments[0] == "mcp_servers")
            .map(|h| h.segments[1].as_str())
            .filter(|&n| n != name)
            .collect();
        names.sort_unstable();
        names.dedup();
        names.len()
    }
}

// --- Showing it ---------------------------------------------------------------

/// `v` with every value under an `env` or `headers` key masked, for display.
pub(super) fn masked(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, val)| {
                    let val = if (k == "env" || k == "headers") && val.is_object() {
                        Value::Object(
                            val.as_object()
                                .unwrap()
                                .keys()
                                .map(|kk| (kk.clone(), json!("••••••")))
                                .collect(),
                        )
                    } else if (k == "env" || k == "headers") && val.is_array() {
                        Value::Array(
                            val.as_array()
                                .unwrap()
                                .iter()
                                .map(|el| match el {
                                    Value::Object(obj) => Value::Object(
                                        obj.iter()
                                            .map(|(ek, ev)| {
                                                if ek == "name" || ek == "key" {
                                                    (ek.clone(), ev.clone())
                                                } else {
                                                    (ek.clone(), json!("••••••"))
                                                }
                                            })
                                            .collect(),
                                    ),
                                    Value::String(s) => match s.split_once('=') {
                                        Some((ek, _)) => json!(format!("{ek}=••••••")),
                                        None => json!("••••••"),
                                    },
                                    _ => json!("••••••"),
                                })
                                .collect(),
                        )
                    } else {
                        masked(val)
                    };
                    (k.clone(), val)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(masked).collect()),
        other => other.clone(),
    }
}

/// A line diff of `a` against `b` (`-` removed, `+` added, two spaces kept).
pub(super) fn diff(a: &str, b: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            out.push_str(&format!("  {}\n", a[i]));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            out.push_str(&format!("+ {}\n", b[j]));
            j += 1;
        } else {
            out.push_str(&format!("- {}\n", a[i]));
            i += 1;
        }
    }
    out
}

fn mask_args_and_url(v: &mut Value) {
    if let Some(args) = v.get_mut("args").and_then(Value::as_array_mut) {
        let mut after_flag = false;
        for a in args.iter_mut() {
            if after_flag {
                *a = json!("••••••");
            }
            after_flag = a.as_str() == Some("--passphrase");
        }
    }
    if let Some(url) = v.get_mut("url") {
        if let Some(u) = url.as_str() {
            let mut out = u.to_string();
            if let Some(q) = out.find('?') {
                out.truncate(q);
                out.push_str("?••••••");
            }
            if let Some(scheme) = out.find("://") {
                let rest = &out[scheme + 3..];
                if let Some(at) = rest.find('@').filter(|&at| !rest[..at].contains('/')) {
                    out = format!("{}••••••@{}", &out[..scheme + 3], &rest[at + 1..]);
                }
            }
            *url = json!(out);
        }
    }
}

/// For display, `v` masked further than [`masked`]: a value after a
/// `--passphrase` in `args`, and the user-info and query of a `url`. Used on
/// the entry being replaced, which an older config may have written by hand.
pub(super) fn masked_entry(v: &Value) -> Value {
    let mut v = masked(v);
    mask_args_and_url(&mut v);
    if let Some(transport) = v.get_mut("transport").filter(|t| t.is_object()) {
        mask_args_and_url(transport);
    }
    v
}

/// What `mcp install` shows (RB-010.2 Part B): only its own entry, as a diff
/// against the entry it replaces, and how many other servers the file keeps
/// unchanged. Nothing of another server, or of the rest of the file, is
/// printed.
pub(super) fn shown_change_with(
    old: &str,
    root_key: &str,
    name: &str,
    previous: &Option<Value>,
    entry: &Value,
    is_toml: bool,
) -> String {
    let named = |v: &Value| {
        let mut m = serde_json::Map::new();
        m.insert(name.to_string(), v.clone());
        serde_json::to_string_pretty(&Value::Object(m)).unwrap()
    };
    let before = previous
        .as_ref()
        .map(|p| named(&masked_entry(p)))
        .unwrap_or_default();
    let mut out = diff(&before, &named(&masked_entry(entry)));
    // RB-011.2: what the replaced entry had that this one doesn't, by name
    // only (an `env` block's names, never its values).
    if let Some(prev) = previous.as_ref().and_then(Value::as_object) {
        let dropped: Vec<String> = prev
            .iter()
            .filter(|(k, _)| entry.get(k.as_str()).is_none())
            .filter(|(_, v)| !v.as_object().is_some_and(|m| m.is_empty()))
            .map(|(k, v)| match v.as_object() {
                Some(m) => format!(
                    "its `{k}` block: {}",
                    m.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
                None => format!("its `{k}`"),
            })
            .collect();
        if !dropped.is_empty() {
            out.push_str(&format!(
                "(replaces the entry, dropping {})\n",
                dropped.join("; ")
            ));
        }
    }
    let others = if is_toml {
        toml_mcp::count_other_servers(old, name)
    } else {
        serde_json::from_str::<Value>(old)
            .ok()
            .and_then(|v| v.get(root_key).and_then(Value::as_object).cloned())
            .map_or(0, |m| m.keys().filter(|k| k.as_str() != name).count())
    };
    out.push_str(&format!(
        "({others} other server{} in the file left unchanged)\n",
        if others == 1 { "" } else { "s" }
    ));
    out
}

/// Ask `question` at the terminal; `true` for yes.
pub(super) fn confirm(question: &str) -> Result<bool, String> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(
            "not at a terminal, so nothing was written; pass --yes to write without \
                    asking, or --print to see it"
                .into(),
        );
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// Write `text` to `path` atomically: a new temp file beside it, synced,
/// given the old file's mode, then renamed over it.
pub(super) fn write_atomically(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().ok_or("no parent directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.mnemo-{}.tmp",
        path.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if let Ok(old) = std::fs::metadata(path) {
            std::fs::set_permissions(&tmp, old.permissions())?;
        }
        std::fs::rename(&tmp, path)
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("writing {}: {e}", path.display())
    })
}

/// What the server will need for this brain's secret, said once.
pub(super) fn secret_note(brain: &str) -> Option<String> {
    use mnemo_engine::keys::{self, SecretKind};
    let info = keys::file_info(brain).ok()?;
    match info.kind {
        SecretKind::Passphrase => Some(
            "this brain uses a passphrase: the server will need MNEMO_PASSPHRASE in its \
             environment, or the passphrase in the keychain (nothing secret is written to the \
             config)"
                .into(),
        ),
        SecretKind::Key => {
            let stored = keys::default_store()
                .and_then(|s| s.get(&info.salt).ok().flatten())
                .is_some();
            (!stored).then(|| {
                "this brain's key isn't in this machine's keychain: run `mnemo unlock` first, or \
                 give the server MNEMO_KEY or MNEMO_KEY_FILE"
                    .into()
            })
        }
    }
}

fn previous_passphrase(previous: &Option<Value>) -> Option<String> {
    let prev = previous.as_ref()?;
    if let Some(pp) = prev
        .pointer("/env/MNEMO_PASSPHRASE")
        .and_then(Value::as_str)
    {
        return Some(pp.to_string());
    }
    if let Some(arr) = prev.pointer("/transport/env").and_then(Value::as_array) {
        for el in arr {
            if let Some(obj) = el.as_object() {
                let key = obj
                    .get("name")
                    .or_else(|| obj.get("key"))
                    .and_then(Value::as_str);
                if key == Some("MNEMO_PASSPHRASE") {
                    if let Some(val) = obj.get("value").and_then(Value::as_str) {
                        return Some(val.to_string());
                    }
                }
            } else if let Some(s) = el.as_str() {
                if let Some(val) = s.strip_prefix("MNEMO_PASSPHRASE=") {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Offer to move a `MNEMO_PASSPHRASE` the old entry carried into the
/// keychain, at a terminal. `--yes` never moves one. Returns whether the
/// entry can now be written without it.
fn move_passphrase(previous: &Option<Value>, brain: &str, yes: bool) -> Result<(), String> {
    use mnemo_engine::keys::{self, StoredSecret};
    let Some(pp) = previous_passphrase(previous) else {
        return Ok(());
    };
    let pp = zeroize::Zeroizing::new(pp);
    if yes {
        return Err(
            "the entry being replaced holds MNEMO_PASSPHRASE, and --yes never moves it: \
                    run this at a terminal to move it into the keychain, or remove it from the \
                    config first; nothing was written"
                .into(),
        );
    }
    if !confirm("The entry being replaced holds MNEMO_PASSPHRASE. Move it into the keychain?")? {
        return Err("left as it is; nothing was written (the new entry carries no secret)".into());
    }
    let store =
        keys::default_store().ok_or("no keychain is available here; nothing was written")?;
    store.check_available().map_err(|e| e.to_string())?;
    // It must open the brain before it's kept.
    mnemo_engine::Mnemo::open_read_only(brain, &pp)
        .map_err(|e| format!("that passphrase doesn't open {brain} ({e}); nothing was written"))?;
    let info = keys::file_info(brain).map_err(|e| e.to_string())?;
    keys::store_and_check(&*store, &info.salt, &StoredSecret::Passphrase(pp), brain)
        .map_err(|e| e.to_string())?;
    println!("moved MNEMO_PASSPHRASE into {}", store.describe());
    Ok(())
}

/// Run `mcp install`.
pub fn run(o: Install) -> Result<(), String> {
    let p = plan(&o)?;
    let client = client_name(o.client);
    if let Some((claude, dir)) = &p.claude {
        let json = serde_json::to_string(&p.entry).unwrap();
        println!(
            "{client} ({} scope): claude mcp add-json {} '{json}' --scope {}",
            p.scope.word(),
            o.name,
            p.scope.word()
        );
        if o.print {
            return Ok(());
        }
        if !o.yes && !confirm("Run it?")? {
            return Err("nothing was written".into());
        }
        let out = std::process::Command::new(claude)
            .args(["mcp", "add-json", &o.name, &json, "--scope", p.scope.word()])
            .current_dir(dir)
            .output()
            .map_err(|e| format!("running claude: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "claude mcp add-json failed: {} (if a server named {} is already there, remove \
                 it with `claude mcp remove {} --scope {}`, then run this again)",
                String::from_utf8_lossy(&out.stderr).trim(),
                o.name,
                o.name,
                p.scope.word()
            ));
        }
    } else {
        let path = p.file.clone().unwrap();
        let old = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let (new, previous, shown) = match p.format {
            ConfigFormat::Json(root_key) => {
                let (new, prev) = merged_under(&old, root_key, &o.name, &p.entry)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let shown = shown_change_with(&old, root_key, &o.name, &prev, &p.entry, false);
                (new, prev, shown)
            }
            ConfigFormat::Toml => {
                let (new, prev) = toml_mcp::merge_server(&old, &o.name, &p.entry)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                let shown = shown_change_with(&old, "mcp_servers", &o.name, &prev, &p.entry, true);
                (new, prev, shown)
            }
        };
        println!("{client} ({} scope): {}", p.scope.word(), path.display());
        print!("{shown}");
        if o.print {
            return Ok(());
        }
        move_passphrase(&previous, &o.file, o.yes)?;
        if previous.is_some()
            && !o.yes
            && !confirm(&format!("Replace the server named {}?", o.name))?
        {
            return Err("nothing was written".into());
        }
        if previous.is_none() && !o.yes && !confirm("Write it?")? {
            return Err("nothing was written".into());
        }
        write_atomically(&path, &new)?;
        println!("wrote {}", path.display());
        // Local-scope project files (and Cursor's project file for the project
        // brain) are per-user, so git is told to leave them out.
        if p.scope == Scope::Local
            || (o.project && p.scope == Scope::Project && o.client == Client::Cursor)
        {
            exclude_file(&path);
        }
    }
    if let Some(note) = secret_note(&o.file) {
        eprintln!("note: {note}");
    }
    // RB-010.4 item 4: the server's first start would otherwise fetch the
    // model before it answers the client.
    #[cfg(feature = "embed-candle")]
    if !mnemo_engine::builtin::is_installed() {
        eprintln!(
            "note: the built-in embedder's model ({}) isn't in the cache yet: run `mnemo \
             embedder install` now, or the server's first start fetches it before it answers \
             the client",
            mnemo_engine::builtin::human_size(mnemo_engine::builtin::download_size())
        );
    }
    Ok(())
}

/// List a file in `.git/info/exclude`'s marked block, unless git tracks it.
pub(super) fn exclude_file(path: &Path) {
    use super::project;
    let Some(dir) = path.parent() else { return };
    let (Ok(root), Ok(common)) = (project::toplevel(dir), project::common_dir(dir)) else {
        return;
    };
    let file = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if project::tracked(&root, &file) {
        eprintln!(
            "note: git tracks {}, so it can't be left out of commits",
            file.display()
        );
        return;
    }
    let Some(line) = project::exclude_line(&root, &file) else {
        return;
    };
    let ex = project::exclude_path(&common);
    let old = std::fs::read_to_string(&ex).unwrap_or_default();
    let new = project::with_excluded(&old, &[line]);
    if new != old {
        if let Err(e) = write_atomically(&ex, &new) {
            eprintln!("note: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_keeps_other_servers_and_their_text() {
        let old = "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"other\": {\"command\": \"x\",   \"args\": []}\n  }\n}\n";
        let entry = json!({"command": "mnemo", "args": ["serve", "--mcp", "--shared", "b"]});
        let (new, prev) = merged_under(old, "mcpServers", "mnemo", &entry).unwrap();
        assert!(prev.is_none());
        assert!(
            new.contains("{\"command\": \"x\",   \"args\": []}"),
            "{new}"
        );
        assert!(new.find("theme").unwrap() < new.find("mcpServers").unwrap());
        let v: Value = serde_json::from_str(&new).unwrap();
        assert_eq!(v["mcpServers"]["mnemo"]["args"][2], "--shared");
    }

    #[test]
    fn env_and_headers_are_masked_for_display() {
        let v = json!({"mcpServers": {"a": {"env": {"MNEMO_PASSPHRASE": "hunter2"}, "headers": {"Authorization": "Bearer t"}}}});
        let s = serde_json::to_string(&masked(&v)).unwrap();
        assert!(!s.contains("hunter2") && !s.contains("Bearer"), "{s}");
        assert!(s.contains("MNEMO_PASSPHRASE"));
    }

    #[test]
    fn toml_mcp_insert_idempotent_preserve_comments_and_undo() {
        let entry = json!({
            "command": r"C:\Program Files\mnemo\mnemo.exe",
            "args": ["-C", r"C:\work\repo", "serve", "--mcp", "--shared"],
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 60,
        });
        // 1. Insert into empty file.
        let (created, prev) = toml_mcp::merge_server("", "mnemo", &entry).unwrap();
        assert!(prev.is_none());
        assert!(created.starts_with("[mcp_servers.mnemo]\n"), "{created}");
        assert!(created.contains("startup_timeout_sec = 10"), "{created}");
        assert!(created.contains("tool_timeout_sec = 60"), "{created}");
        // Round-trip Windows backslashes cleanly.
        let read_back = toml_mcp::read_server(&created, "mnemo").unwrap().unwrap();
        assert_eq!(read_back, entry);
        // Removing sole section yields empty string (file removable on --undo).
        assert_eq!(toml_mcp::remove_server(&created, "mnemo").unwrap(), "");

        // 2. Insert into existing file with comments, unrelated tables, multiline
        //    string containing `[mcp_servers.mnemo]`, and `[hooks.state."..."]`.
        let existing = concat!(
            "# Top comment\n",
            "model = \"gpt-5\"\n",
            "notes = \"\"\"\n",
            "[mcp_servers.mnemo]\n",
            "not_a_real_table = true\n",
            "\"\"\"\n",
            "\n",
            "# Other server\n",
            "[mcp_servers.sqlite]\n",
            "command = \"sqlite-mcp\"\n",
            "args = [\"/tmp/db\"]\n",
            "\n",
            "# User hook trust state — MUST NEVER be altered\n",
            "[hooks.state.\"/repo/.codex/hooks.json:SessionStart:0:0\"]\n",
            "trusted_hash = \"sha256:deadbeef\"\n",
        );
        let (merged1, prev1) = toml_mcp::merge_server(existing, "mnemo", &entry).unwrap();
        assert!(prev1.is_none());
        assert!(merged1.contains("# Top comment"), "{merged1}");
        assert!(merged1.contains("not_a_real_table = true"), "{merged1}");
        assert!(merged1.contains("[mcp_servers.sqlite]"), "{merged1}");
        assert!(
            merged1.contains("trusted_hash = \"sha256:deadbeef\""),
            "{merged1}"
        );
        assert_eq!(toml_mcp::count_other_servers(&merged1, "mnemo"), 1);

        // 3. Idempotent re-run is byte-identical.
        let (merged2, prev2) = toml_mcp::merge_server(&merged1, "mnemo", &entry).unwrap();
        assert_eq!(prev2, Some(entry.clone()));
        assert_eq!(merged2, merged1);

        // 4. Replacing `[mcp_servers.mnemo]` in the middle preserves comment
        //    attached to the following table verbatim.
        let middle = concat!(
            "# Header\n",
            "[mcp_servers.mnemo]\n",
            "command = \"old-mnemo\"\n",
            "args = [\"serve\", \"--mcp\", \"--shared\"]\n",
            "\n",
            "# Comment belonging to sqlite\n",
            "[mcp_servers.sqlite]\n",
            "command = \"sqlite-mcp\"\n",
        );
        let entry2 = json!({
            "command": "mnemo",
            "args": ["serve", "--mcp", "--shared"],
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 60,
        });
        let (replaced, prev_mid) = toml_mcp::merge_server(middle, "mnemo", &entry2).unwrap();
        assert_eq!(prev_mid.unwrap()["command"], "old-mnemo");
        assert!(
            replaced.contains("# Comment belonging to sqlite\n[mcp_servers.sqlite]"),
            "{replaced}"
        );
        assert!(!replaced.contains("old-mnemo"), "{replaced}");

        // 5. Undo removes only `[mcp_servers.mnemo]`, restoring comments & tables.
        let undone = toml_mcp::remove_server(&merged1, "mnemo").unwrap();
        assert_eq!(undone, existing);
    }

    #[test]
    fn rb023_1_toml_mcp_utf8_multiline_arrays_unicode_escapes_walkback_and_dotted_keys() {
        let entry = json!({
            "command": "mnemo",
            "args": ["serve", "--mcp", "--shared"],
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 60,
        });

        // 1. Non-ASCII UTF-8 (em-dash, accented, CJK, emoji) inside multiline
        //    basic & literal strings + nested multiline arrays starting with `[`.
        let rich = concat!(
            "developer_instructions = \"\"\"\n",
            "Use MNemo — 日本語 & café 🚀\n",
            "[not_a_table]\n",
            "\"\"\"\n",
            "literal_note = '''\n",
            "Em-dash — naïve 日本語\n",
            "'''\n",
            "matrix = [\n",
            "  [1, 2],\n",
            "  [\"prod\"],\n",
            "]\n",
            "inline_obj = {\n",
            "  nested = [\"a\", \"b\"]\n",
            "}\n",
        );
        let (merged, prev) = toml_mcp::merge_server(rich, "mnemo", &entry).unwrap();
        assert!(prev.is_none());
        assert!(merged.contains("Use MNemo — 日本語 & café 🚀"), "{merged}");
        assert!(merged.contains("[\"prod\"]"), "{merged}");
        assert!(merged.contains("[mcp_servers.mnemo]"), "{merged}");
        assert_eq!(toml_mcp::remove_server(&merged, "mnemo").unwrap(), rich);

        // 2. `\uXXXX`, `\UXXXXXXXX`, and unknown non-ASCII escape `\é` in basic strings.
        let escaped_toml = concat!(
            "[mcp_servers.mnemo]\n",
            "command = \"/opt/caf\\u00e9/\\U0001F680/mnemo\"\n",
            "args = [\"serve\", \"--note\", \"a\\éb\"]\n",
            "startup_timeout_sec = 10\n",
            "tool_timeout_sec = 60\n",
        );
        let parsed = toml_mcp::read_server(escaped_toml, "mnemo")
            .unwrap()
            .unwrap();
        assert_eq!(parsed["command"], "/opt/café/🚀/mnemo");
        assert_eq!(parsed["args"][2], "a\\éb");

        // 3. Comment walkback stops at blank-line boundary (never slices into
        //    a comment or `# ... """` closing line belonging to `[mcp_servers.mnemo]`).
        let walkback = concat!(
            "[mcp_servers.mnemo]\n",
            "command = \"old-mnemo\"\n",
            "args = [\"serve\"]\n",
            "note = \"\"\"\n",
            "hello\n",
            "# end \"\"\"\n",
            "\n",
            "# Comment for sqlite\n",
            "[mcp_servers.sqlite]\n",
            "command = \"sqlite-mcp\"\n",
        );
        let (replaced, _) = toml_mcp::merge_server(walkback, "mnemo", &entry).unwrap();
        assert!(!replaced.contains("# end"), "{replaced}");
        assert!(
            replaced.contains("\n\n# Comment for sqlite\n[mcp_servers.sqlite]"),
            "{replaced}"
        );

        // 4. Dotted keys under `[mcp_servers]` and top-level `mcp_servers.mnemo.*`
        //    are refused instead of producing duplicate tables.
        let dotted_under_table = "[mcp_servers]\nmnemo.command = \"mnemo\"\n";
        assert!(toml_mcp::merge_server(dotted_under_table, "mnemo", &entry).is_err());
        let dotted_top_level = "mcp_servers.mnemo.command = \"mnemo\"\n";
        assert!(toml_mcp::merge_server(dotted_top_level, "mnemo", &entry).is_err());
    }

    #[test]
    fn t3code_check_rules_and_secret_masking() {
        let valid = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["serve", "--mcp", "--shared"],
                "env": [],
            }
        });
        assert!(check_rules(&valid, Scope::User).is_ok());

        // Pathless invariant: `-C` and positional `.mnemo` paths are rejected, while `--attach` is allowed.
        let with_attach = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["serve", "--mcp", "--shared", "--attach", "personal:/tmp/p.mnemo:ro"],
                "env": [],
            }
        });
        assert!(check_rules(&with_attach, Scope::User).is_ok());

        let with_dash_c = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["-C", "/tmp/repo", "serve", "--mcp", "--shared"],
                "env": [],
            }
        });
        assert!(check_rules(&with_dash_c, Scope::User).is_err());

        let with_brain_arg = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["serve", "--mcp", "--shared", "/tmp/repo/.git/mnemo/project.mnemo"],
                "env": [],
            }
        });
        assert!(check_rules(&with_brain_arg, Scope::User).is_err());

        let with_secret_env = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["serve", "--mcp", "--shared"],
                "env": [{"name": "MNEMO_PASSPHRASE", "value": "hunter2"}],
            }
        });
        assert!(check_rules(&with_secret_env, Scope::User).is_err());

        // T3 `transport.env` array entries and `transport.args --passphrase` are masked in display.
        let masked_str = serde_json::to_string(&masked_entry(&with_secret_env)).unwrap();
        assert!(!masked_str.contains("hunter2"), "{masked_str}");
        assert!(masked_str.contains("MNEMO_PASSPHRASE"), "{masked_str}");
        assert_eq!(
            previous_passphrase(&Some(with_secret_env)).as_deref(),
            Some("hunter2")
        );

        let kv_env = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "/usr/local/bin/mnemo",
                "args": ["serve", "--mcp", "--shared", "--passphrase", "topsecret"],
                "env": ["MNEMO_PASSPHRASE=hunter3"],
            }
        });
        let masked_kv = serde_json::to_string(&masked_entry(&kv_env)).unwrap();
        assert!(
            !masked_kv.contains("hunter3") && !masked_kv.contains("topsecret"),
            "{masked_kv}"
        );
        assert_eq!(
            previous_passphrase(&Some(kv_env)).as_deref(),
            Some("hunter3")
        );
    }
}
