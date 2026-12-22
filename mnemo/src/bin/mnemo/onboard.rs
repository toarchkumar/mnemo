//! 12.2 step 5: `mnemo onboard`, one command that sets up a project's memory
//! for Claude Code, Cursor and (v0.21.2) Antigravity, safe to run again
//! (`docs/design/12.2-onboard.md`, sections 2 and 4).
//!
//! It finds or creates the project brain (`<git-common-dir>/mnemo/
//! project.mnemo`) with a generated key in the keychain, installs the
//! built-in model, and wires each client: the MCP server, the hooks, and a
//! skill or rule file with the guide's card. It shows the whole plan first
//! (only its own entries, masked, as RB-010.2 asks) and asks once; `--yes`
//! writes without asking, `--print` only shows, and with no terminal and no
//! `--yes` it shows the plan, writes nothing, and exits 3. A re-run writes
//! only what's missing or out of date. `--undo` removes what it wrote,
//! never the brain, its key or the model.
//!
//! The scopes:
//! - **`local`** (the default): Claude Code's local scope through `claude
//!   mcp add-json`, hooks in `.claude/settings.local.json`, and Cursor's
//!   project files, all listed in `.git/info/exclude`. Commands are the
//!   running binary's absolute path, since a client started from the GUI
//!   may not have `~/.local/bin` on its PATH.
//! - **`project`**: `.mcp.json`, `.claude/settings.json` and Cursor's files,
//!   meant to be committed, with bare `mnemo` commands.
//!
//! Antigravity (v0.21.2, hooks added in v0.23.0) gets a workspace plugin under
//! `.agents/plugins/mnemo/` (`plugin.json`, `mcp_config.json`, and
//! `hooks.json`, using `-C <root>` in `local` scope and pathless `mnemo` in
//! `project` scope, listed in `.git/info/exclude` in `local` scope), the
//! always-on rule (`.agents/rules/mnemo.md`), and `agy` CLI allow rules in
//! `~/.gemini/antigravity-cli/settings.json` (never touching
//! `~/.gemini/config/config.json`). `--undo` removes them plus any legacy
//! v0212-2 onboard entry in `~/.gemini/config/mcp_config.json` without
//! deleting Antigravity's global file.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::hook::Client;
use super::mcp_install as mi;
use super::project;

/// Where `onboard` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Scope {
    /// For this user only (Claude Code's local scope, files left out of git).
    Local,
    /// Committed with the project, for a team where everyone runs onboard.
    Project,
}

impl Scope {
    fn word(self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Project => "project",
        }
    }
}

/// The clients `onboard` wires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Target {
    /// Claude Code.
    ClaudeCode,
    /// Cursor.
    Cursor,
    /// Google Antigravity: workspace plugin (MCP server + hooks), rule, and
    /// `agy` CLI allow rules.
    Antigravity,
    /// OpenAI Codex: `.codex/config.toml` + `.codex/hooks.json`.
    Codex,
    /// VS Code / GitHub Copilot: `.vscode/mcp.json` +
    /// `.github/instructions/mnemo.instructions.md`.
    #[value(alias = "copilot")]
    Vscode,
    /// Windsurf / Devin Desktop: `.devin/mcp_config*.json`,
    /// `.devin/rules/mnemo.md`, and `.devin/hooks.v1.json`.
    #[value(alias = "windsurf")]
    Devin,
    /// Gemini CLI: MCP-only `.gemini/settings.json`.
    GeminiCli,
    /// T3 Code: MCP-only environment-wide
    /// `${T3CODE_HOME:-~/.t3}/userdata/settings.json` (strictly pathless).
    #[value(name = "t3code", alias = "t3", alias = "t3-code")]
    T3Code,
}

/// `onboard`'s options.
pub struct Opts {
    pub clients: Vec<Target>,
    pub scope: Scope,
    pub hook_budget: Option<usize>,
    pub yes: bool,
    pub print: bool,
    pub no_model: bool,
    pub undo: bool,
    pub plugin: bool,
    pub moved: bool,
    /// `None`: keep what an earlier run chose.
    pub wake: Option<Wake>,
    /// v0.26.0 (`REV-030.3`, `REV-031.2`): `Some(true)` wires PreToolUse edit
    /// guardrails, `Some(false)` omits/removes them, `None` enables on fresh
    /// onboard and preserves the prior choice on bare re-runs.
    pub guardrails: Option<bool>,
    /// v0.28.0 (`REV-035.2`, `REV-036.1`): `Some(true)` wires SessionStart,
    /// `Some(false)` omits/removes SessionStart while preserving MCP + passive
    /// capture + PreToolUse guardrails, `None` enables on fresh onboard and
    /// preserves the prior choice on bare re-runs.
    pub start_hook: Option<bool>,
    /// v0.30.0 (`REV-041.2`, `REV-042.1`): `Some(true)` runs Day-1 bootstrap
    /// even on an existing brain (`--bootstrap`), `Some(false)` skips it on a
    /// fresh brain (`--no-bootstrap`), `None` runs automatically on a freshly
    /// created brain only.
    pub bootstrap: Option<bool>,
    /// v0.30.0 (`REV-041.3`, `REV-042.2`): `Some(true)` enables deterministic
    /// hook auto-staging (`--auto-stage`), `Some(false)` wires
    /// `--no-auto-stage` into hooks, `None` enables on fresh onboard and
    /// preserves the prior choice on bare re-runs.
    pub auto_stage: Option<bool>,
    /// v0.25.0 (`REV-029.1`): attach personal brain as `:ro` (default).
    pub with_personal: bool,
    /// v0.25.0 (`REV-029.1`): implies `--with-personal` and attaches as `:rw`.
    pub personal_rw: bool,
    /// v0.25.0 (`REV-029.3`): remove personal attach wiring on re-run.
    pub without_personal: bool,
    /// v0.25.0 (`REV-029.3`): repeatable local-only `--attach` specs.
    pub attach: Vec<String>,
    /// v0.32.0 (`REV-050.1`): explicit local `.mnemo` brain path to create or
    /// adopt and bind in `~/.mnemo/workspaces.json`.
    pub brain: Option<PathBuf>,
}

/// The MCP server's name in every client.
const NAME: &str = "mnemo";
/// The plugin and its marketplace (`.claude-plugin/marketplace.json`).
const PLUGIN: &str = "mnemo@mnemo-engine";
const MARKETPLACE: &str = "toarchkumar/mnemo";
/// The hook timeouts written into the configs, in seconds. 13a adds the
/// per-turn hook (`user-prompt`), and `stop` when `--wake stop` asks for it.
/// v0.26.0 (`REV-030.3`, `REV-031.2`) adds default-on `pre-tool-use` edit
/// guardrails.
const TIMEOUTS: [(&str, &str, u64); 6] = [
    ("session-start", "SessionStart", 15),
    ("pre-compact", "PreCompact", 30),
    ("session-end", "SessionEnd", 30),
    ("user-prompt", "UserPromptSubmit", 10),
    ("pre-tool-use", "PreToolUse", 5),
    ("stop", "Stop", 10),
];
/// Cursor's names for the same events (its per-turn hook is
/// `postToolUse`, which the hook gates to once a minute; its edit guardrail
/// event is camelCase `preToolUse`).
const CURSOR_EVENTS: [(&str, &str); 6] = [
    ("session-start", "sessionStart"),
    ("pre-compact", "preCompact"),
    ("session-end", "sessionEnd"),
    ("user-prompt", "postToolUse"),
    ("pre-tool-use", "preToolUse"),
    ("stop", "stop"),
];
/// v0.23.0 (REV-026.1) + v0.28.0 (`REV-036.2`): Antigravity's hook events and
/// timeouts in `.agents/plugins/mnemo/hooks.json`. `Stop` is always included
/// because Antigravity has no `SessionEnd`/`PreCompact` and `Stop` runs fast
/// incremental tail saves in addition to wake checks. Advisory edit guardrails
/// run via `PreInvocation`; v0.28.0 adds grouped `PreToolUse` strictly on file
/// mutation tools to enforce opt-in `protect.read_only` (`{}` on non-protected
/// paths, NEVER `"decision":"allow"`).
const ANTIGRAVITY_EVENTS: [(&str, &str, u64); 4] = [
    ("session-start", "SessionStart", 15),
    ("user-prompt", "PreInvocation", 10),
    ("pre-tool-use", "PreToolUse", 5),
    ("stop", "Stop", 30),
];
/// v0.23.0 (REV-026.2): OpenAI Codex `.codex/hooks.json` top-level events
/// (grouped `matcher` + `hooks`). v0.26.0 adds default-on `PreToolUse`.
const CODEX_EVENTS: [(&str, &str, u64); 5] = [
    ("session-start", "SessionStart", 15),
    ("user-prompt", "UserPromptSubmit", 10),
    ("pre-tool-use", "PreToolUse", 5),
    ("pre-compact", "PreCompact", 30),
    ("stop", "Stop", 10),
];
/// v0.23.0 (REV-026.3): Windsurf / Devin Desktop `.devin/hooks.v1.json`
/// top-level events (grouped `matcher` + `hooks`, NOT nested under `"hooks"`).
/// v0.26.0 adds default-on `PreToolUse`.
const DEVIN_EVENTS: [(&str, &str, u64); 6] = [
    ("session-start", "SessionStart", 15),
    ("user-prompt", "UserPromptSubmit", 10),
    ("pre-tool-use", "PreToolUse", 5),
    ("post-compaction", "PostCompaction", 30),
    ("session-end", "SessionEnd", 30),
    ("stop", "Stop", 10),
];

/// v0.26.0 (`REV-031.2`) + v0.28.0 (`REV-036.2`): exact editor-specific
/// `PreToolUse` / `preToolUse` file-mutation matchers across all 5 hook editors.
fn guardrail_matcher(client: Client) -> Option<&'static str> {
    match client {
        Client::ClaudeCode => Some("Edit|Write|MultiEdit|NotebookEdit"),
        Client::Cursor => Some("Write|Edit|StrReplace|MultiEdit"),
        Client::Codex => Some("apply_patch|Edit|Write"),
        Client::Devin => Some("edit|write|Edit|Write|str_replace.*"),
        Client::Antigravity => Some(
            "write_to_file|replace_file_content|multi_replace_file_content|edit_file|write_file|Edit|Write|MultiEdit",
        ),
    }
}

/// `onboard --wake`: whether the Stop continuation is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Wake {
    /// Write the Stop hook: an agent finishing a turn is kept going for a
    /// pre-approved task or a message to it by id.
    Stop,
    /// Don't (remove it if an earlier run wrote it).
    Off,
}

struct BindPlan {
    cloud_notice: Option<String>,
    already_bound: bool,
}

/// What a run knows about the project.
struct Ctx {
    root: PathBuf,
    /// Git common directory when inside a git work tree, or `None` for a
    /// non-git workspace (`REV-048.1`).
    common: Option<PathBuf>,
    brain: PathBuf,
    /// Pending or existing `~/.mnemo/workspaces.json` binding for this run.
    bind: Option<BindPlan>,
    /// Whether this workspace is bound in `~/.mnemo/workspaces.json`.
    bound_in_registry: bool,
    exe: String,
    home: PathBuf,
    scope: Scope,
    budget: Option<usize>,
    plugin: bool,
    wake: Option<Wake>,
    guardrails: Option<bool>,
    start_hook: Option<bool>,
    auto_stage: Option<bool>,
    attaches: Vec<mnemo_engine::AttachSpec>,
}

/// One thing the plan does (or found already right).
enum Item {
    /// Create the brain with a generated key.
    CreateBrain,
    /// Bind `workspace_root -> brain_path` atomically in `~/.mnemo/workspaces.json`.
    BindWorkspace { cloud_notice: Option<String> },
    /// Create the user's personal brain (`~/.mnemo/personal.mnemo` or
    /// `$MNEMO_PERSONAL_BRAIN`) when `--with-personal` / `--personal-rw` is
    /// passed and it does not exist yet.
    CreatePersonalBrain(PathBuf, bool),
    /// The brain is there, and its key opens it: where the key came from,
    /// in a few words (never a key, never a path but a file's name).
    BrainOk(String),
    /// Install the built-in model (only a build with `embed-candle` has one).
    #[cfg_attr(not(feature = "embed-candle"), allow(dead_code))]
    InstallModel(String),
    /// Day-1 auto-bootstrap from local git history, repo ADRs, and Claude
    /// auto-memory, staged strictly as `[Hypothesis]`.
    Bootstrap(super::import_cmd::BootstrapPreview),
    /// A note in the plan (left alone, something to know): one to look at.
    Note(String),
    /// A note that something couldn't be read or merged.
    Failed(String),
    /// A note that something was skipped (`--no-model`, no client).
    Skip(String),
    /// Something already right: `line` for an agent, `what` (a short noun
    /// phrase) for a person at a terminal.
    Ok { line: String, what: String },
    /// Write (or create) a file. `tty` is what a person at a terminal sees.
    Write {
        path: PathBuf,
        old: Option<String>,
        new: String,
        shown: String,
        tty: Vec<(Mark, String)>,
    },
    /// Delete a file `onboard` wrote.
    Remove { path: PathBuf },
    /// Run the `claude` CLI in the project's root. `tty`: what a person at a
    /// terminal sees (none for the first half of a replacement).
    Claude {
        args: Vec<String>,
        what: String,
        tty: Option<(Mark, String)>,
    },
}

/// ONBOARD-UX: how a line is tagged at a terminal, as a boot log tags its
/// lines (SysV init, systemd): `[  OK   ]`, `[ ADDED ]`, ... A tag reports
/// what's true or done, in the past tense; the plan before a write says
/// "will" instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Add,
    Change,
    Same,
    Remove,
    Warn,
    Failed,
    Skip,
}

impl Mark {
    /// The word in the brackets, centred in seven columns.
    fn tag(self) -> &'static str {
        match self {
            Mark::Same => "  OK   ",
            Mark::Add => " ADDED ",
            Mark::Change => "UPDATED",
            Mark::Remove => "REMOVED",
            Mark::Warn => " WARN  ",
            Mark::Failed => "FAILED ",
            Mark::Skip => "SKIPPED",
        }
    }
    /// The plan's verb before a write, for the same line.
    fn verb(self) -> &'static str {
        match self {
            Mark::Add => "Will add",
            Mark::Change => "Will update",
            Mark::Remove => "Will remove",
            Mark::Same => "Already right",
            Mark::Warn | Mark::Failed => "Needs attention",
            Mark::Skip => "Will skip",
        }
    }
    /// The brand colour of the word, via the shared `term.rs` palette.
    fn tone(self) -> crate::term::Tone {
        use crate::term::Tone;
        match self {
            Mark::Same | Mark::Add => Tone::Teal,
            Mark::Change | Mark::Remove | Mark::Warn => Tone::Amber,
            Mark::Failed => Tone::Crimson,
            Mark::Skip => Tone::Dim,
        }
    }
}

/// ONBOARD-UX: the plan's groups at a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Brain,
    Model,
    Bootstrap,
    ClaudeCode,
    Cursor,
    Antigravity,
    Codex,
    Vscode,
    Devin,
    GeminiCli,
    T3Code,
    Git,
    Other,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Brain => "Brain",
            Section::Model => "Model",
            Section::Bootstrap => "Bootstrap",
            Section::ClaudeCode => "Claude Code",
            Section::Cursor => "Cursor",
            Section::Antigravity => "Antigravity",
            Section::Codex => "Codex",
            Section::Vscode => "VS Code",
            Section::Devin => "Devin",
            Section::GeminiCli => "Gemini CLI",
            Section::T3Code => "T3 Code",
            Section::Git => "Git",
            Section::Other => "Clients",
        }
    }
}

impl Item {
    fn is_change(&self) -> bool {
        match self {
            Item::Write { old, new, .. } => old.as_deref() != Some(new.as_str()),
            Item::CreateBrain
            | Item::BindWorkspace { .. }
            | Item::CreatePersonalBrain(_, _)
            | Item::InstallModel(_)
            | Item::Bootstrap(_)
            | Item::Remove { .. }
            | Item::Claude { .. } => true,
            Item::BrainOk(_)
            | Item::Note(_)
            | Item::Failed(_)
            | Item::Skip(_)
            | Item::Ok { .. } => false,
        }
    }
}

/// `p` from the project's root, with `/` on every OS.
fn rel(ctx: &Ctx, p: &Path) -> String {
    match p.strip_prefix(&ctx.root) {
        Ok(r) => r
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => p.display().to_string(),
    }
}

/// How the plan names a file: from the project's root, or from `~` for one
/// outside it (Antigravity's global MCP file), with `/` on every OS as
/// `rel` does.
fn label(ctx: &Ctx, p: &Path) -> String {
    if p.starts_with(&ctx.root) {
        return rel(ctx, p);
    }
    match p.strip_prefix(&ctx.home) {
        Ok(r) => {
            let parts: Vec<String> = r
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            format!("~/{}", parts.join("/"))
        }
        Err(_) => p.display().to_string(),
    }
}

/// The program word of a hook command, always quoted (RB-011.3): a hook's
/// command is run by a shell, and a path can hold anything. On Windows it's
/// written with `/`, which Git Bash, `cmd` and PowerShell all run, and no
/// Windows path holds a `"`. Elsewhere `\`, `"`, `$` and `` ` `` are escaped,
/// as POSIX `sh` reads them inside double quotes.
fn quote(s: &str) -> String {
    if cfg!(windows) {
        format!("\"{}\"", s.replace('\\', "/"))
    } else {
        let mut q = String::from("\"");
        for c in s.chars() {
            if matches!(c, '\\' | '"' | '$' | '`') {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    }
}

/// The command a config runs: the binary's absolute path (local), or
/// `mnemo` from the PATH (project).
fn command(ctx: &Ctx) -> String {
    match ctx.scope {
        Scope::Local => ctx.exe.clone(),
        Scope::Project => "mnemo".into(),
    }
}

/// The hook command for `event` (appending `--no-auto-stage` when disabled).
fn hook_command_with_auto_stage(
    ctx: &Ctx,
    client: Client,
    event: &str,
    include_auto_stage: bool,
) -> String {
    let client_word = match client {
        Client::ClaudeCode => "claude-code",
        Client::Cursor => "cursor",
        Client::Antigravity => "antigravity",
        Client::Codex => "codex",
        Client::Devin => "devin",
    };
    let mut c = match (client, ctx.scope) {
        // Antigravity (plugin dir cwd), Codex, and Devin pass `-C <repo>` in
        // local scope so hooks resolve the project brain from any cwd.
        (Client::Antigravity | Client::Codex | Client::Devin, Scope::Local) => format!(
            "{} -C {} hook {event} --client {client_word}",
            quote(&command(ctx)),
            quote(&ctx.root.display().to_string()),
        ),
        _ => format!(
            "{} hook {event} --client {client_word}",
            quote(&command(ctx))
        ),
    };
    if event == "session-start" {
        if let Some(b) = ctx.budget {
            c.push_str(&format!(" --budget {b}"));
        }
    }
    if !include_auto_stage
        && matches!(
            event,
            "user-prompt" | "pre-compact" | "session-end" | "post-compaction" | "stop"
        )
    {
        c.push_str(" --no-auto-stage");
    }
    if matches!(event, "session-start" | "user-prompt") {
        for spec in &ctx.attaches {
            let formatted = format!(
                "{}:{}:{}",
                spec.alias,
                spec.path.display(),
                spec.mode.as_str()
            );
            c.push_str(&format!(" --attach {}", quote(&formatted)));
        }
    }
    c
}

/// The first word of a command line, unquoted: a double-quoted word (with
/// `sh`'s backslash escapes inside it) or one up to the first space.
fn first_word(cmd: &str) -> (std::borrow::Cow<'_, str>, &str) {
    let cmd = cmd.trim_start();
    if let Some(rest) = cmd.strip_prefix('"') {
        let mut word = String::new();
        let mut chars = rest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return (word.into(), &rest[i + 1..]),
                '\\' => match chars.clone().next() {
                    Some((_, n)) if matches!(n, '\\' | '"' | '$' | '`') => {
                        word.push(n);
                        chars.next();
                    }
                    _ => word.push(c),
                },
                c => word.push(c),
            }
        }
        (word.into(), "")
    } else {
        match cmd.find(' ') {
            Some(i) => (cmd[..i].into(), &cmd[i..]),
            None => (cmd.into(), ""),
        }
    }
}

/// Whether a path's file name is `mnemo` (or `mnemo.exe`).
fn is_mnemo(program: &str) -> bool {
    // Both separators: a config written on Windows is read anywhere.
    let name = program.rsplit(['/', '\\']).next().unwrap_or("");
    name == "mnemo" || name.eq_ignore_ascii_case("mnemo.exe")
}

/// The subcommand tail after `mnemo [-C <dir>] hook `, if `cmd` is one of our
/// hook commands.
fn hook_subcmd(cmd: &str) -> Option<&str> {
    let (program, mut rest) = first_word(cmd);
    if !is_mnemo(&program) {
        return None;
    }
    rest = rest.trim_start();
    // Local Antigravity hooks pass `-C <repo>` before `hook`.
    if let Some(after_flag) = rest.strip_prefix("-C") {
        if after_flag.starts_with(' ') {
            let (_, after_dir) = first_word(after_flag);
            rest = after_dir.trim_start();
        } else if let Some(after_eq) = after_flag.strip_prefix('=') {
            let (_, after_dir) = first_word(after_eq);
            rest = after_dir.trim_start();
        }
    }
    rest.strip_prefix("hook ")
}

/// Whether a hook command is one `onboard` writes: `mnemo` (any directory),
/// optional `-C <dir>`, then `hook`.
pub fn is_our_hook(cmd: &str) -> bool {
    hook_subcmd(cmd).is_some()
}

/// Extract `(command, args)` from either a flat MCP entry (`{command, args}`)
/// or T3 Code's canonical `McpServerConfig` (`{enabled, transport: {command, args, ...}}`).
fn server_command_and_args(entry: &Value) -> (Option<&str>, Option<&[Value]>) {
    let src = entry
        .get("transport")
        .filter(|v| v.is_object())
        .unwrap_or(entry);
    let cmd = src.get("command").and_then(Value::as_str);
    let args = src.get("args").and_then(Value::as_array).map(Vec::as_slice);
    (cmd, args)
}

/// Whether an MCP entry is one `onboard` (or `mcp install`) writes: the
/// command is `mnemo` (any directory) and `serve` is in the args. Accepts both
/// flat (`command`/`args`) and canonical T3 Code (`transport.command`/
/// `transport.args`) shapes.
pub fn is_our_server(entry: &Value) -> bool {
    let (program, args) = server_command_and_args(entry);
    let program = program.unwrap_or("");
    let serve = args.is_some_and(|a| a.iter().any(|x| x.as_str() == Some("serve")));
    is_mnemo(program) && serve
}

/// v0.20.2 (v0202-4o): the commands a session runs while it waits for
/// work, which Claude Code may run without asking. Each writes only the
/// brain.
const ALLOWED_COMMANDS: [&str; 3] = ["wait", "inbox", "ack"];

/// v0.20.2: every tool of the mnemo MCP server (`mcp__<server>__*`).
const MCP_RULE: &str = "mcp__mnemo__*";

/// v0.21.2 (B2b, REV-022.4): Antigravity CLI (`agy`) MCP allow rules: both the
/// plain server name (`mnemo`, global `mcp_config.json`) and the workspace/global
/// plugin's namespaced server name (`mnemo_mnemo`).
const AGY_MCP_RULES: [&str; 2] = ["mcp(mnemo/*)", "mcp(mnemo_mnemo/*)"];

/// Program spellings for `mnemo`: bare `mnemo`, `~/...` when under `HOME` and
/// shell-plain, and (when `include_abs`) its absolute path (quoted if needed).
fn mnemo_program_spellings(ctx: &Ctx, include_abs: bool) -> Vec<String> {
    // As a session types it: plain when the shell needs no quotes.
    let plain = |p: &str| {
        p.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+~:\\".contains(c))
    };
    let mut programs = vec!["mnemo".to_string()];
    let exe = Path::new(&ctx.exe);
    // `exe` is canonical; `HOME` may not be (macOS's `/var` is `/private/var`).
    let home = std::fs::canonicalize(&ctx.home).unwrap_or_else(|_| ctx.home.clone());
    if let Ok(rest) = exe
        .strip_prefix(&home)
        .or_else(|_| exe.strip_prefix(&ctx.home))
    {
        // A quoted `~` doesn't expand, so a path that needs quotes has no
        // `~` form.
        if let Some(r) = rest.to_str().filter(|r| plain(r)) {
            programs.push(format!("~/{}", r.replace('\\', "/")));
        }
    }
    if include_abs {
        programs.push(if plain(&ctx.exe) {
            ctx.exe.clone()
        } else {
            quote(&ctx.exe)
        });
    }
    programs.dedup();
    programs
}

/// v0.20.2 (v0202-4o): the Claude Code `permissions.allow` rules `onboard`
/// writes. A Bash rule matches the command as written, so each command gets
/// one rule per way a session spells the program: bare `mnemo` (on the
/// PATH), `~/...` when the binary is under the home directory, and (local
/// scope only, since a project's settings are committed) its absolute path.
fn allow_rules(ctx: &Ctx) -> Vec<String> {
    let programs = mnemo_program_spellings(ctx, ctx.scope == Scope::Local);
    let mut out: Vec<String> = programs
        .iter()
        .flat_map(|p| {
            ALLOWED_COMMANDS
                .iter()
                .map(move |c| format!("Bash({p} {c} *)"))
        })
        .collect();
    out.push(MCP_RULE.to_string());
    out
}

/// v0.21.2 (B2b, REV-022.4): the Antigravity CLI (`~/.gemini/antigravity-cli/
/// settings.json`) `permissions.allow` rules `onboard` writes: narrow prefix
/// rules for `mnemo wait`, `inbox`, `ack` plus the mnemo MCP server tools.
/// Global file (never committed), so the absolute binary path is included in
/// both scopes.
fn agy_allow_rules(ctx: &Ctx) -> Vec<String> {
    let programs = mnemo_program_spellings(ctx, true);
    let mut out: Vec<String> = programs
        .iter()
        .flat_map(|p| {
            ALLOWED_COMMANDS
                .iter()
                .map(move |c| format!("command({p} {c})"))
        })
        .collect();
    for r in AGY_MCP_RULES {
        out.push(r.to_string());
    }
    out
}

/// Whether a `permissions.allow` rule is one `onboard` writes for Claude Code:
/// the mnemo MCP server's wildcard, or a Bash rule for `mnemo` (any directory,
/// `~` too) running `wait`, `inbox` or `ack`.
pub fn is_our_rule(rule: &str) -> bool {
    if rule == MCP_RULE {
        return true;
    }
    let Some(inner) = rule.strip_prefix("Bash(").and_then(|r| r.strip_suffix(')')) else {
        return false;
    };
    let (program, rest) = first_word(inner);
    is_mnemo(&program)
        && ALLOWED_COMMANDS
            .iter()
            .any(|c| rest.trim_start() == format!("{c} *"))
}

/// v0.21.2 (B2b): whether a `permissions.allow` rule in `~/.gemini/
/// antigravity-cli/settings.json` is one `onboard` writes.
pub fn is_our_agy_rule(rule: &str) -> bool {
    if AGY_MCP_RULES.contains(&rule) {
        return true;
    }
    let Some(inner) = rule
        .strip_prefix("command(")
        .and_then(|r| r.strip_suffix(')'))
    else {
        return false;
    };
    let (program, rest) = first_word(inner);
    is_mnemo(&program) && ALLOWED_COMMANDS.iter().any(|c| rest.trim() == *c)
}

/// The `permissions` member's text with our allow rules (matched by `ours`)
/// removed, then (when `add`) ours appended; its other members, and the other
/// rules, in their order. `None` when nothing is left.
fn with_allow_rules_matching(
    perms: Option<&str>,
    add: &[String],
    ours: fn(&str) -> bool,
) -> Result<Option<String>, String> {
    let mut m = match perms {
        Some(t) => members(t)?,
        None => Vec::new(),
    };
    let i = m.iter().position(|(k, _)| k == "allow");
    let mut allow: Vec<Value> = match i {
        Some(i) => serde_json::from_str::<Vec<Value>>(&m[i].1)
            .map_err(|_| "permissions.allow isn't a list; left alone".to_string())?,
        None => Vec::new(),
    };
    allow.retain(|r| !r.as_str().is_some_and(ours));
    for r in add {
        let v = Value::String(r.clone());
        if !allow.contains(&v) {
            allow.push(v);
        }
    }
    let text = (!allow.is_empty()).then(|| mi::pretty_at(&Value::Array(allow), 2));
    match (i, text) {
        (Some(i), Some(t)) => m[i].1 = t,
        (Some(i), None) => {
            m.remove(i);
        }
        (None, Some(t)) => m.push(("allow".into(), t)),
        (None, None) => {}
    }
    Ok((!m.is_empty()).then(|| mi::write_object(&m, 1)))
}

fn with_allow_rules(perms: Option<&str>, add: &[String]) -> Result<Option<String>, String> {
    with_allow_rules_matching(perms, add, is_our_rule)
}

/// Our allow rules in a `permissions` member's text.
fn our_rules_matching(perms: Option<&str>, ours: fn(&str) -> bool) -> Vec<String> {
    perms
        .and_then(|t| member(t, "allow").ok().flatten())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .filter(|r| ours(r))
        .map(str::to_string)
        .collect()
}

fn our_rules(perms: Option<&str>) -> Vec<String> {
    our_rules_matching(perms, is_our_rule)
}

/// The text with `key`'s member set to `raw` (a value's JSON text, added
/// last if new), or removed with `None`.
fn set_member_raw(old: &str, key: &str, raw: Option<String>) -> Result<String, String> {
    let mut m = members(old)?;
    match (m.iter().position(|(k, _)| k == key), raw) {
        (Some(i), Some(v)) => m[i].1 = v,
        (Some(i), None) => {
            m.remove(i);
        }
        (None, Some(v)) => m.push((key.to_string(), v)),
        (None, None) => {}
    }
    Ok(format!("{}\n", mi::write_object(&m, 0)))
}

// --- JSON edits ----------------------------------------------------------------

/// The top-level members of a JSON object's text (an empty text is `{}`).
fn members(old: &str) -> Result<Vec<(String, String)>, String> {
    if old.trim().is_empty() {
        return Ok(Vec::new());
    }
    let top: mi::Ordered =
        serde_json::from_str(old).map_err(|e| format!("can't parse it ({e}); left alone"))?;
    Ok(top
        .0
        .into_iter()
        .map(|(k, v)| (k, v.get().to_string()))
        .collect())
}

/// The text with `key`'s member set to `value` (added last if new), or
/// removed with `None`; every other member's text as it was.
fn set_member(old: &str, key: &str, value: Option<&Value>) -> Result<String, String> {
    let mut m = members(old)?;
    match (m.iter().position(|(k, _)| k == key), value) {
        (Some(i), Some(v)) => m[i].1 = mi::pretty_at(v, 1),
        (Some(i), None) => {
            m.remove(i);
        }
        (None, Some(v)) => m.push((key.to_string(), mi::pretty_at(v, 1))),
        (None, None) => {}
    }
    Ok(format!("{}\n", mi::write_object(&m, 0)))
}

/// A member's value.
fn member(old: &str, key: &str) -> Result<Option<Value>, String> {
    Ok(members(old)?
        .into_iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| serde_json::from_str(&v).ok()))
}

/// Claude Code's `hooks` object with our handlers removed, then (when
/// `add`) ours appended, one group per event.
fn claude_hooks(hooks: Option<Value>, add: &[(String, String, u64)]) -> Value {
    let mut obj = match hooks {
        Some(Value::Object(o)) => o,
        _ => serde_json::Map::new(),
    };
    for (_, arr) in obj.iter_mut() {
        if let Some(groups) = arr.as_array_mut() {
            for g in groups.iter_mut() {
                if let Some(hs) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                    hs.retain(|h| {
                        !h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(is_our_hook)
                    });
                }
            }
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|h| !h.is_empty())
            });
        }
    }
    obj.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
    for (event, cmd, timeout) in add {
        let group = if event == "PreToolUse" {
            json!({
                "matcher": guardrail_matcher(Client::ClaudeCode).unwrap_or(""),
                "hooks": [{"type": "command", "command": cmd, "timeout": timeout}]
            })
        } else {
            json!({"hooks": [{"type": "command", "command": cmd, "timeout": timeout}]})
        };
        if let Some(a) = obj
            .entry(event.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            a.push(group);
        }
    }
    Value::Object(obj)
}

/// Cursor's `hooks` object, the same way (its entries sit in the event
/// arrays directly).
fn cursor_hooks(hooks: Option<Value>, add: &[(String, String, u64)]) -> Value {
    let mut obj = match hooks {
        Some(Value::Object(o)) => o,
        _ => serde_json::Map::new(),
    };
    for (_, arr) in obj.iter_mut() {
        if let Some(a) = arr.as_array_mut() {
            a.retain(|h| {
                !h.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_our_hook)
            });
        }
    }
    obj.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
    for (event, cmd, timeout) in add {
        if let Some(a) = obj
            .entry(event.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            let entry = if event == "preToolUse" {
                json!({
                    "matcher": guardrail_matcher(Client::Cursor).unwrap_or(""),
                    "command": cmd,
                    "timeout": timeout
                })
            } else {
                json!({"command": cmd, "timeout": timeout})
            };
            a.push(entry);
        }
    }
    Value::Object(obj)
}

/// Antigravity's named hook object (under the top-level `"mnemo"` key in
/// `.agents/plugins/mnemo/hooks.json`): removes our handlers and appends our
/// flat `{"type": "command", "command": ..., "timeout": ...}` entries (no
/// `matcher`/`hooks` wrapper per REV-026.1 / `hooks.md`).
fn antigravity_hooks(hooks: Option<Value>, add: &[(String, String, u64)]) -> Value {
    let mut obj = match hooks {
        Some(Value::Object(o)) => o,
        _ => serde_json::Map::new(),
    };
    for (_, arr) in obj.iter_mut() {
        if let Some(items) = arr.as_array_mut() {
            for item in items.iter_mut() {
                if let Some(hs) = item.get_mut("hooks").and_then(Value::as_array_mut) {
                    hs.retain(|h| {
                        !h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(is_our_hook)
                    });
                }
            }
            items.retain(|h| {
                let is_ours = h
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_our_hook);
                let empty_group = h
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_some_and(|hs| hs.is_empty());
                !is_ours && !empty_group
            });
        }
    }
    obj.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
    for (event, cmd, timeout) in add {
        if let Some(a) = obj
            .entry(event.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            if event == "PreToolUse" {
                let matcher = guardrail_matcher(Client::Antigravity).unwrap_or("");
                a.push(json!({
                    "matcher": matcher,
                    "hooks": [{"type": "command", "command": cmd, "timeout": timeout}],
                }));
            } else {
                a.push(json!({"type": "command", "command": cmd, "timeout": timeout}));
            }
        }
    }
    Value::Object(obj)
}

/// What a plan shows for a hooks file: only our handlers, and how many
/// others it keeps.
fn shown_hooks(old_hooks: &Option<Value>, ours: &[(String, String, u64)]) -> String {
    let mut out = String::new();
    for (event, cmd, timeout) in ours {
        out.push_str(&format!("+ {event}: {cmd} (timeout {timeout} s)\n"));
    }
    let count = |v: &Value| -> usize {
        v.as_object()
            .map(|o| {
                o.values()
                    .filter_map(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|g| match g.get("hooks").and_then(Value::as_array) {
                                Some(hs) => hs
                                    .iter()
                                    .filter(|h| {
                                        !h.get("command")
                                            .and_then(Value::as_str)
                                            .is_some_and(is_our_hook)
                                    })
                                    .count(),
                                None => usize::from(
                                    !g.get("command")
                                        .and_then(Value::as_str)
                                        .is_some_and(is_our_hook),
                                ),
                            })
                            .sum::<usize>()
                    })
                    .sum()
            })
            .unwrap_or(0)
    };
    let others = old_hooks.as_ref().map_or(0, count);
    out.push_str(&format!(
        "({others} other hook{} in the file left unchanged)\n",
        if others == 1 { "" } else { "s" }
    ));
    out
}

/// The text with server `name` removed from `<root_key>`, preserving all
/// unrelated top-level keys and other servers' raw JSON text and order.
fn without_server_under(old: &str, root_key: &str, name: &str) -> Result<String, String> {
    let mut top = members(old)?;
    let Some(pos) = top.iter().position(|(k, _)| k == root_key) else {
        return Ok(old.to_string());
    };
    let servers: mi::Ordered = serde_json::from_str(&top[pos].1)
        .map_err(|e| format!("its {root_key} isn't an object ({e}); left alone"))?;
    let inner: Vec<(String, String)> = servers
        .0
        .into_iter()
        .filter(|(k, _)| k != name)
        .map(|(k, v)| (k, v.get().to_string()))
        .collect();
    if inner.is_empty() {
        // The last server gone: the member goes too, so a file onboard made
        // is left empty, and removed (unless `keep = true`, e.g. T3 Code's
        // settings.json, which is kept as `{}`).
        top.remove(pos);
    } else {
        top[pos].1 = mi::write_object(&inner, 1);
    }
    Ok(format!("{}\n", mi::write_object(&top, 0)))
}

fn read(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

// --- The plan --------------------------------------------------------------------

fn append_attach_args(ctx: &Ctx, args: &mut Vec<String>) {
    for spec in &ctx.attaches {
        args.push("--attach".into());
        args.push(format!(
            "{}:{}:{}",
            spec.alias,
            spec.path.display(),
            spec.mode.as_str()
        ));
    }
}

/// Extract `--attach` specs from an existing MCP server entry's `args` array
/// (flat `args` or canonical T3 Code `transport.args`).
fn extract_attaches_from_entry(entry: &Value) -> Vec<mnemo_engine::AttachSpec> {
    let (_, Some(arr)) = server_command_and_args(entry) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < arr.len() {
        let Some(s) = arr[i].as_str() else {
            i += 1;
            continue;
        };
        let raw = if s == "--attach" {
            i += 1;
            arr.get(i).and_then(Value::as_str)
        } else {
            s.strip_prefix("--attach=")
        };
        if let Some(r) = raw {
            if let Ok(mut spec) = mnemo_engine::AttachSpec::parse(r) {
                spec.path = project::plain(spec.path);
                if !out.iter().any(|existing: &mnemo_engine::AttachSpec| {
                    existing.alias.eq_ignore_ascii_case(&spec.alias)
                }) {
                    out.push(spec);
                }
            }
        }
        i += 1;
    }
    out
}

/// Scan existing MCP server entries for the targeted clients to preserve
/// previously configured `--attach` specs on bare `mnemo onboard` re-runs
/// (`REV-029.3`).
fn existing_client_attaches(ctx: &Ctx, targets: &[Target]) -> Vec<mnemo_engine::AttachSpec> {
    let mut entries: Vec<Value> = Vec::new();
    let read_json_server = |path: PathBuf, root_key: &str| -> Option<Value> {
        let text = read(&path).ok().flatten()?;
        let servers = member(&text, root_key).ok().flatten()?;
        let e = servers.get(NAME)?;
        is_our_server(e).then(|| e.clone())
    };
    for t in targets {
        match t {
            Target::ClaudeCode => {
                if let Some(e) = claude_local_entry(ctx) {
                    if is_our_server(&e) {
                        entries.push(e);
                    }
                }
                if let Some(e) = read_json_server(ctx.root.join(".mcp.json"), "mcpServers") {
                    entries.push(e);
                }
            }
            Target::Cursor => {
                if let Some(e) = read_json_server(ctx.root.join(".cursor/mcp.json"), "mcpServers") {
                    entries.push(e);
                }
            }
            Target::Antigravity => {
                if let Some(e) = read_json_server(
                    ctx.root.join(".agents/plugins/mnemo/mcp_config.json"),
                    "mcpServers",
                ) {
                    entries.push(e);
                }
            }
            Target::Codex => {
                if let Ok(Some(text)) = read(&ctx.root.join(".codex/config.toml")) {
                    if let Ok(Some(e)) = mi::toml_mcp::read_server(&text, NAME) {
                        if is_our_server(&e) {
                            entries.push(e);
                        }
                    }
                }
            }
            Target::Vscode => {
                if let Some(e) = read_json_server(ctx.root.join(".vscode/mcp.json"), "servers") {
                    entries.push(e);
                }
            }
            Target::Devin => {
                if let Some(e) =
                    read_json_server(ctx.root.join(".devin/mcp_config.local.json"), "mcpServers")
                {
                    entries.push(e);
                }
            }
            Target::GeminiCli => {
                if let Some(e) =
                    read_json_server(ctx.root.join(".gemini/settings.json"), "mcpServers")
                {
                    entries.push(e);
                }
            }
            Target::T3Code => {
                if let Some(e) = read_json_server(mi::t3code_settings_path(&ctx.home), "mcpServers")
                {
                    entries.push(e);
                }
            }
        }
    }
    let mut out = Vec::new();
    for entry in &entries {
        for spec in extract_attaches_from_entry(entry) {
            if !out.iter().any(|existing: &mnemo_engine::AttachSpec| {
                existing.alias.eq_ignore_ascii_case(&spec.alias)
            }) {
                out.push(spec);
            }
        }
    }
    out
}

type OnboardAttaches = (Vec<mnemo_engine::AttachSpec>, Option<(PathBuf, bool)>);

/// Merge existing client attachments with explicit `--with-personal`,
/// `--personal-rw`, `--without-personal`, and `--attach` flags (`REV-029.1`,
/// `REV-029.3`).
fn resolve_onboard_attaches(
    ctx: &Ctx,
    targets: &[Target],
    o: &Opts,
) -> Result<OnboardAttaches, String> {
    if o.undo || ctx.scope == Scope::Project {
        return Ok((Vec::new(), None));
    }
    let mut merged = existing_client_attaches(ctx, targets);
    if o.without_personal {
        merged.retain(|s| !s.alias.eq_ignore_ascii_case("personal"));
    }
    let mut personal_to_create = None;
    if o.with_personal || o.personal_rw {
        let (personal_path, is_default) = project::personal_path()?;
        if is_default {
            project::refuse_link(&personal_path)?;
        }
        if !personal_path.is_file() {
            personal_to_create = Some((personal_path.clone(), is_default));
        }
        let mode = if o.personal_rw {
            mnemo_engine::AttachMode::ReadWrite
        } else {
            mnemo_engine::AttachMode::ReadOnly
        };
        let spec = mnemo_engine::AttachSpec::new("personal", project::plain(personal_path), mode)
            .map_err(|e| e.to_string())?
            .with_auto_discovered(is_default);
        if let Some(existing) = merged
            .iter_mut()
            .find(|s| s.alias.eq_ignore_ascii_case("personal"))
        {
            *existing = spec;
        } else {
            merged.push(spec);
        }
    }
    for raw in &o.attach {
        let mut spec = mnemo_engine::AttachSpec::parse(raw).map_err(|e| e.to_string())?;
        spec.path = project::plain(spec.path);
        if let Some(existing) = merged
            .iter_mut()
            .find(|s| s.alias.eq_ignore_ascii_case(&spec.alias))
        {
            *existing = spec;
        } else {
            merged.push(spec);
        }
    }
    if !merged.is_empty() {
        mnemo_engine::AttachSpec::validate_list(&merged, Some(&ctx.brain))
            .map_err(|e| e.to_string())?;
    }
    Ok((merged, personal_to_create))
}

/// The MCP entry for a client.
fn server_entry(ctx: &Ctx, client: Client) -> Value {
    let mut args: Vec<String> = Vec::new();
    if client == Client::Cursor {
        args.extend(["-C".to_string(), "${workspaceFolder}".to_string()]);
    }
    args.extend(["serve", "--mcp", "--shared"].map(String::from));
    append_attach_args(ctx, &mut args);
    json!({"type": "stdio", "command": command(ctx), "args": args})
}

/// `~/.claude.json`'s local-scope `mnemo` entry for this project.
fn claude_local_entry(ctx: &Ctx) -> Option<Value> {
    let text = std::fs::read_to_string(ctx.home.join(".claude.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let key = ctx.root.to_string_lossy();
    v.get("projects")?
        .get(key.as_ref())?
        .get("mcpServers")?
        .get(NAME)
        .cloned()
}

/// Whether an MCP entry is the one `onboard` would write, member for member
/// (RB-011.2): an entry of ours with anything more in it, such as an `env`
/// block, isn't "already right" and is replaced. An empty `env` or
/// `headers` counts as none, since a client may add one.
///
/// For canonical T3 Code entries (`want` has a `transport` object), both
/// canonical (`{enabled: true, transport: {type: "stdio", command, args, env: []}}`)
/// and equivalent flat (`{command, args}` with optional `type: "stdio"`,
/// `enabled: true`, or empty `env`/`headers`) forms count as equivalent so
/// re-runs are idempotent without overwriting a matching snippet.
fn same_server(have: &Value, want: &Value) -> bool {
    let is_empty_map_or_vec = |x: &Value| {
        x.as_object().is_some_and(|m| m.is_empty()) || x.as_array().is_some_and(|a| a.is_empty())
    };
    let strip_empty_env = |v: &Value| -> Value {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            o.retain(|k, x| !((k == "env" || k == "headers") && is_empty_map_or_vec(x)));
            if let Some(t) = o.get_mut("transport").and_then(Value::as_object_mut) {
                t.retain(|k, x| !((k == "env" || k == "headers") && is_empty_map_or_vec(x)));
            }
        }
        v
    };
    let norm_want = strip_empty_env(want);
    let norm_have = strip_empty_env(have);
    if norm_have == norm_want {
        return true;
    }
    // Canonical T3 Code equivalence for flat `{command, args}` snippets.
    if want.get("transport").is_some_and(Value::is_object)
        && have.get("transport").is_none()
        && norm_have.is_object()
    {
        let obj = norm_have.as_object().unwrap();
        let allowed_keys = obj
            .keys()
            .all(|k| matches!(k.as_str(), "command" | "args" | "type" | "enabled"));
        let type_ok = obj.get("type").is_none_or(|t| t.as_str() == Some("stdio"));
        let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        if allowed_keys && type_ok {
            if let (Some(cmd), Some(args)) = (obj.get("command"), obj.get("args")) {
                let lifted = json!({
                    "enabled": enabled,
                    "transport": {
                        "type": "stdio",
                        "command": cmd,
                        "args": args,
                    }
                });
                return lifted == norm_want;
            }
        }
    }
    false
}

/// An MCP server merged into (or, on undo, out of) a JSON config file under
/// `"mcpServers"`. `keep`: the client made the file, so undo never removes it.
fn plan_server_file(
    ctx: &Ctx,
    path: &Path,
    entry: &Value,
    keep: bool,
    undo: bool,
    items: &mut Vec<Item>,
) {
    plan_server_file_under(ctx, path, "mcpServers", entry, keep, undo, items);
}

/// An MCP server merged into (or, on undo, out of) a JSON config file under
/// `root_key` (`"mcpServers"`, or VS Code's `"servers"`).
fn plan_server_file_under(
    ctx: &Ctx,
    path: &Path,
    root_key: &str,
    entry: &Value,
    keep: bool,
    undo: bool,
    items: &mut Vec<Item>,
) {
    let label = label(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    let text = old.clone().unwrap_or_default();
    let existing = match member(&text, root_key) {
        Ok(v) => v.and_then(|s| s.get(NAME).cloned()),
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    if let Some(e) = &existing {
        if !is_our_server(e) {
            return items.push(Item::Note(format!(
                "{label}: a server named {NAME} that isn't mnemo's is there; left alone"
            )));
        }
    }
    if undo {
        if existing.is_none() {
            return;
        }
        match without_server_under(&text, root_key, NAME) {
            Ok(new) if keep => items.push(Item::Write {
                path: path.to_path_buf(),
                old,
                new,
                shown: format!("- the {NAME} server\n"),
                tty: vec![(Mark::Remove, format!("the MCP server ({label})"))],
            }),
            Ok(new) => items.push(remove_or_write(
                path,
                old,
                new,
                format!("- the {NAME} server\n"),
                vec![(Mark::Remove, format!("the MCP server ({label})"))],
            )),
            Err(e) => items.push(Item::Failed(format!("{label}: {e}"))),
        }
        return;
    }
    if existing.as_ref().is_some_and(|e| same_server(e, entry)) {
        return items.push(Item::Ok {
            line: format!("{label}: the MCP server is already right"),
            what: format!("the MCP server ({label})"),
        });
    }
    match mi::merged_under(&text, root_key, NAME, entry) {
        Ok((new, previous)) => {
            let shown = mi::shown_change_with(&text, root_key, NAME, &previous, entry, false);
            let mark = if existing.is_some() {
                Mark::Change
            } else {
                Mark::Add
            };
            items.push(Item::Write {
                path: path.to_path_buf(),
                old,
                new,
                shown,
                tty: vec![(mark, format!("the MCP server ({label})"))],
            });
        }
        Err(e) => items.push(Item::Failed(format!("{label}: {e}"))),
    }
}

/// On undo, a file left as an empty object is removed (onboard made it).
fn remove_or_write(
    path: &Path,
    old: Option<String>,
    new: String,
    shown: String,
    tty: Vec<(Mark, String)>,
) -> Item {
    let empty = serde_json::from_str::<Value>(&new)
        .ok()
        .and_then(|v| v.as_object().map(|o| o.is_empty()))
        .unwrap_or(false);
    if empty {
        Item::Remove {
            path: path.to_path_buf(),
        }
    } else {
        Item::Write {
            path: path.to_path_buf(),
            old,
            new,
            shown,
            tty,
        }
    }
}

/// A hooks file (Claude Code's settings, or Cursor's hooks.json).
fn plan_hooks_file(ctx: &Ctx, client: Client, path: &Path, undo: bool, items: &mut Vec<Item>) {
    let label = rel(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    let text = old.clone().unwrap_or_default();
    let hooks = match member(&text, "hooks") {
        Ok(h) => h,
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    // The Stop continuation, PreToolUse guardrails, and SessionStart hook: as
    // flags say, else as an earlier run left them (fresh onboard defaults Stop
    // off, guardrails on, and SessionStart on; bare re-runs preserve the
    // existing choice).
    let (has_any_ours, has_start_hook, has_stop, has_guardrails, has_no_auto_stage) = hooks
        .as_ref()
        .map_or((false, false, false, false, false), |h| {
            let mut any = false;
            let mut start = false;
            let mut stop = false;
            let mut guard = false;
            let mut no_auto = false;
            let mut walk = vec![h];
            while let Some(v) = walk.pop() {
                match v {
                    Value::Object(o) => {
                        if let Some(c) = o.get("command").and_then(Value::as_str) {
                            if is_our_hook(c) {
                                any = true;
                                if hook_subcmd(c).is_some_and(|s| s.starts_with("session-start")) {
                                    start = true;
                                }
                                if hook_subcmd(c).is_some_and(|s| s.starts_with("stop")) {
                                    stop = true;
                                }
                                if hook_subcmd(c).is_some_and(|s| s.starts_with("pre-tool-use")) {
                                    guard = true;
                                }
                                if c.split_whitespace().any(|t| t == "--no-auto-stage") {
                                    no_auto = true;
                                }
                            }
                        }
                        walk.extend(o.values());
                    }
                    Value::Array(a) => walk.extend(a.iter()),
                    _ => {}
                }
            }
            (any, start, stop, guard, no_auto)
        });
    let stop = match ctx.wake {
        Some(Wake::Stop) => true,
        Some(Wake::Off) => false,
        None => has_stop,
    };
    let include_guardrails = match ctx.guardrails {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_guardrails
            } else {
                true
            }
        }
    };
    let include_start_hook = match ctx.start_hook {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_start_hook
            } else {
                true
            }
        }
    };
    let include_auto_stage = match ctx.auto_stage {
        Some(b) => b,
        None => !(has_any_ours && has_no_auto_stage),
    };
    let ours: Vec<(String, String, u64)> = if undo {
        Vec::new()
    } else {
        TIMEOUTS
            .iter()
            .filter(|(event, _, _)| {
                (*event != "session-start" || include_start_hook)
                    && (*event != "stop" || stop)
                    && (*event != "pre-tool-use" || include_guardrails)
            })
            .map(|(event, claude_event, timeout)| {
                let name = match client {
                    Client::ClaudeCode => claude_event.to_string(),
                    Client::Cursor => CURSOR_EVENTS
                        .iter()
                        .find(|(e, _)| e == event)
                        .map(|(_, c)| c.to_string())
                        .unwrap(),
                    Client::Antigravity | Client::Codex | Client::Devin => {
                        unreachable!("Antigravity, Codex and Devin use dedicated hook planners")
                    }
                };
                (
                    name,
                    hook_command_with_auto_stage(ctx, client, event, include_auto_stage),
                    *timeout,
                )
            })
            .collect()
    };
    let new_hooks = match client {
        Client::ClaudeCode => claude_hooks(hooks.clone(), &ours),
        Client::Cursor => cursor_hooks(hooks.clone(), &ours),
        Client::Antigravity | Client::Codex | Client::Devin => {
            unreachable!("Antigravity, Codex and Devin use dedicated hook planners")
        }
    };
    let empty = new_hooks.as_object().is_some_and(|o| o.is_empty());
    let mut new = match set_member(&text, "hooks", (!empty).then_some(&new_hooks)) {
        Ok(t) => t,
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    // v0.20.2 (v0202-4o): Claude Code's allow rules for the wake commands,
    // in the same file.
    let perms_old: Option<String> = match members(&text) {
        Ok(m) => m
            .into_iter()
            .find(|(k, _)| k == "permissions")
            .map(|(_, v)| v),
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    let rules = if client == Client::ClaudeCode && !undo {
        allow_rules(ctx)
    } else {
        Vec::new()
    };
    let had_rules = our_rules(perms_old.as_deref());
    if client == Client::ClaudeCode {
        let perms_new = match with_allow_rules(perms_old.as_deref(), &rules) {
            Ok(p) => p,
            Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
        };
        new = match set_member_raw(&new, "permissions", perms_new) {
            Ok(t) => t,
            Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
        };
    }
    if client == Client::Cursor && !undo && member(&new, "version").ok().flatten().is_none() {
        // Cursor's hooks.json starts with its version.
        let mut m = members(&new).unwrap_or_default();
        m.insert(0, ("version".into(), "1".into()));
        new = format!("{}\n", mi::write_object(&m, 0));
    }
    if undo {
        if hooks == member(&new, "hooks").ok().flatten() && had_rules.is_empty() {
            return;
        }
        // Cursor's version alone left: the file was ours.
        let only_version = members(&new)
            .map(|m| m.iter().all(|(k, _)| k == "version"))
            .unwrap_or(false);
        let new = if client == Client::Cursor && only_version {
            "{}\n".to_string()
        } else {
            new
        };
        let (mut shown, mut tty) = (String::new(), Vec::new());
        if hooks != member(&new, "hooks").ok().flatten() {
            shown.push_str("- mnemo's hooks\n");
            tty.push((Mark::Remove, format!("mnemo's hooks ({label})")));
        }
        if !had_rules.is_empty() {
            shown.push_str(&format!(
                "- mnemo's {} permissions.allow rules\n",
                had_rules.len()
            ));
            tty.push((Mark::Remove, format!("mnemo's allow rules ({label})")));
        }
        items.push(remove_or_write(path, old, new, shown, tty));
        return;
    }
    if old.as_deref() == Some(new.as_str()) {
        let (line, what) = if client == Client::ClaudeCode {
            (
                format!("{label}: the hooks and allow rules are already right"),
                format!(
                    "{} and {} allow rules",
                    hooks_count(ours.len()),
                    rules.len()
                ),
            )
        } else {
            (
                format!("{label}: the hooks are already right"),
                hooks_count(ours.len()),
            )
        };
        return items.push(Item::Ok { line, what });
    }
    let mut shown = shown_hooks(&hooks, &ours);
    let mut tty = hook_changes(&hooks, &ours, &label);
    if client == Client::ClaudeCode {
        let added: Vec<&String> = rules.iter().filter(|r| !had_rules.contains(r)).collect();
        let gone = had_rules.iter().filter(|r| !rules.contains(r)).count();
        for r in &added {
            shown.push_str(&format!("+ permissions.allow: {r}\n"));
        }
        if gone > 0 {
            shown.push_str(&format!("- {gone} older mnemo allow rule(s)\n"));
        }
        if !added.is_empty() || gone > 0 {
            // The rules are the change, not "the file".
            tty.retain(|(m, l)| !(*m == Mark::Change && *l == label));
            tty.push((
                if had_rules.is_empty() {
                    Mark::Add
                } else {
                    Mark::Change
                },
                format!("allow rules for mnemo wait, inbox, ack and its MCP tools ({label})"),
            ));
        } else {
            tty.push((Mark::Same, format!("{} allow rules", rules.len())));
        }
    }
    items.push(Item::Write {
        path: path.to_path_buf(),
        old,
        new,
        shown,
        tty,
    });
}

fn hooks_count(n: usize) -> String {
    format!("{n} hook{}", if n == 1 { "" } else { "s" })
}

/// Our handlers in a `hooks` object, in either client's shape: (event,
/// command, timeout).
fn our_hooks(hooks: &Option<Value>) -> Vec<(String, String, Option<u64>)> {
    let mut out = Vec::new();
    let Some(Value::Object(o)) = hooks else {
        return out;
    };
    for (event, arr) in o {
        for g in arr.as_array().into_iter().flatten() {
            let handlers: Vec<&Value> = match g.get("hooks").and_then(Value::as_array) {
                Some(hs) => hs.iter().collect(),
                None => vec![g],
            };
            for h in handlers {
                if let Some(c) = h.get("command").and_then(Value::as_str) {
                    if is_our_hook(c) {
                        let t = h.get("timeout").and_then(Value::as_u64);
                        out.push((event.clone(), c.to_string(), t));
                    }
                }
            }
        }
    }
    out
}

/// ONBOARD-UX: each of our hooks marked added, changed, already right or
/// removed, with the already-right ones counted in one line.
fn hook_changes(
    old_hooks: &Option<Value>,
    ours: &[(String, String, u64)],
    label: &str,
) -> Vec<(Mark, String)> {
    let had = our_hooks(old_hooks);
    let (mut added, mut changed) = (Vec::new(), Vec::new());
    let mut same = 0;
    for (event, cmd, timeout) in ours {
        let before: Vec<_> = had.iter().filter(|(e, _, _)| e == event).collect();
        if before
            .iter()
            .any(|(_, c, t)| c == cmd && *t == Some(*timeout))
        {
            same += 1;
        } else if before.is_empty() {
            added.push(event.clone());
        } else {
            changed.push(event.clone());
        }
    }
    let mut gone: Vec<String> = had
        .iter()
        .filter(|(e, _, _)| !ours.iter().any(|(o, _, _)| o == e))
        .map(|(e, _, _)| e.clone())
        .collect();
    gone.sort_unstable();
    gone.dedup();
    // One line per mark: "the A, B and C hooks, in <file>".
    let mut out = Vec::new();
    for (mark, events) in [
        (Mark::Add, added),
        (Mark::Change, changed),
        (Mark::Remove, gone),
    ] {
        if !events.is_empty() {
            let noun = if events.len() == 1 { "hook" } else { "hooks" };
            out.push((mark, format!("the {} {noun} ({label})", and_list(&events))));
        }
    }
    if out.is_empty() {
        // Only the rest of the file changed (Cursor's `version`, say).
        out.push((Mark::Change, label.to_string()));
    }
    if same > 0 {
        out.push((Mark::Same, hooks_count(same)));
    }
    out
}

/// Lines added and removed between `old` and `new` (a longest common
/// subsequence of lines; the files are a few hundred lines at most).
fn line_changes(old: &str, new: &str) -> (usize, usize) {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let mut row = vec![0usize; b.len() + 1];
    for x in &a {
        let mut diag = 0;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = if x == y { diag + 1 } else { up.max(row[j]) };
            diag = up;
        }
    }
    let common = row[b.len()];
    (b.len() - common, a.len() - common)
}

/// A generated file (the skill, the Cursor rule).
fn plan_generated(
    ctx: &Ctx,
    path: &Path,
    content: String,
    what: &str,
    undo: bool,
    items: &mut Vec<Item>,
) {
    let label = rel(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{label}: {e}"))),
    };
    let ours = old
        .as_deref()
        .is_some_and(|t| t.contains(mnemo_engine::guide::ONBOARD_HEADER));
    match (&old, ours, undo) {
        (None, _, true) => {}
        (Some(_), false, _) => items.push(Item::Note(format!(
            "{label}: a file mnemo onboard didn't write is there; left alone"
        ))),
        (Some(_), true, true) => items.push(Item::Remove {
            path: path.to_path_buf(),
        }),
        (Some(t), true, false) if *t == content => items.push(Item::Ok {
            line: format!("{label}: already right"),
            what: what.to_string(),
        }),
        (_, _, false) => {
            let lines = content.lines().count();
            let tty = match &old {
                None => (Mark::Add, format!("{what} ({label})")),
                Some(o) => {
                    let (added, removed) = line_changes(o, &content);
                    (
                        Mark::Change,
                        format!("{what} ({label}, +{added} -{removed} lines)"),
                    )
                }
            };
            items.push(Item::Write {
                path: path.to_path_buf(),
                old: old.clone(),
                new: content,
                shown: format!("+ the guide's card ({lines} lines)\n"),
                tty: vec![tty],
            });
        }
    }
}

/// Claude Code's MCP entry in its local scope, through the `claude` CLI.
fn plan_claude_local(ctx: &Ctx, claude: &Path, undo: bool, items: &mut Vec<Item>) {
    let _ = claude;
    let entry = server_entry(ctx, Client::ClaudeCode);
    let existing = claude_local_entry(ctx);
    if let Some(e) = &existing {
        if !is_our_server(e) {
            return items.push(Item::Note(format!(
                "Claude Code (local scope): a server named {NAME} that isn't mnemo's is there; \
                 left alone"
            )));
        }
    }
    let remove = vec![
        "mcp".to_string(),
        "remove".into(),
        NAME.into(),
        "--scope".into(),
        "local".into(),
    ];
    if undo {
        if existing.is_some() {
            items.push(Item::Claude {
                args: remove,
                what: "remove the MCP server (local scope)".into(),
                tty: Some((Mark::Remove, "the MCP server (local scope)".into())),
            });
        }
        return;
    }
    if existing.as_ref().is_some_and(|e| same_server(e, &entry)) {
        return items.push(Item::Ok {
            line: "Claude Code (local scope): the MCP server is already right".into(),
            what: "the MCP server (local scope)".into(),
        });
    }
    if existing.is_some() {
        items.push(Item::Claude {
            args: remove,
            what: "replace the MCP server (local scope): remove the old one".into(),
            tty: None,
        });
    }
    let json = serde_json::to_string(&entry).unwrap();
    items.push(Item::Claude {
        args: vec![
            "mcp".into(),
            "add-json".into(),
            NAME.into(),
            json,
            "--scope".into(),
            "local".into(),
        ],
        what: "add the MCP server (local scope)".into(),
        tty: Some(if existing.is_some() {
            (Mark::Change, "the MCP server (local scope)".into())
        } else {
            (Mark::Add, "the MCP server (local scope)".into())
        }),
    });
}

fn plan_claude(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let claude = mi::on_path("claude");
    if ctx.plugin {
        let Some(_) = claude else {
            return items.push(Item::Note(
                "Claude Code: --plugin needs the `claude` CLI on the PATH; nothing was done for \
                 Claude Code"
                    .into(),
            ));
        };
        let args = if undo {
            vec![
                "plugin".into(),
                "uninstall".into(),
                PLUGIN.into(),
                "--scope".into(),
                ctx.scope.word().into(),
            ]
        } else {
            vec![
                "plugin".into(),
                "install".into(),
                "mnemo".into(),
                "--marketplace".into(),
                MARKETPLACE.into(),
                "--scope".into(),
                ctx.scope.word().into(),
                "-y".into(),
            ]
        };
        let what = if undo {
            "uninstall the mnemo plugin"
        } else {
            "install the mnemo plugin (its MCP server, hooks and skill)"
        };
        let tty = if undo {
            (Mark::Remove, "the mnemo plugin".to_string())
        } else {
            (
                Mark::Add,
                "the mnemo plugin (its MCP server, hooks and skill)".to_string(),
            )
        };
        return items.push(Item::Claude {
            args,
            what: what.into(),
            tty: Some(tty),
        });
    }
    // The MCP server.
    match (ctx.scope, &claude) {
        (Scope::Local, Some(c)) => plan_claude_local(ctx, c, undo, items),
        // Without `claude`, the local scope falls back to `.mcp.json`, left
        // out of git.
        _ => plan_server_file(
            ctx,
            &ctx.root.join(".mcp.json"),
            &server_entry(ctx, Client::ClaudeCode),
            false,
            undo,
            items,
        ),
    }
    let settings = match ctx.scope {
        Scope::Local => ".claude/settings.local.json",
        Scope::Project => ".claude/settings.json",
    };
    plan_hooks_file(
        ctx,
        Client::ClaudeCode,
        &ctx.root.join(settings),
        undo,
        items,
    );
    plan_generated(
        ctx,
        &ctx.root.join(".claude/skills/mnemo/SKILL.md"),
        mnemo_engine::guide::skill_md(),
        "the skill",
        undo,
        items,
    );
}

fn plan_cursor(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    plan_server_file(
        ctx,
        &ctx.root.join(".cursor/mcp.json"),
        &server_entry(ctx, Client::Cursor),
        false,
        undo,
        items,
    );
    plan_hooks_file(
        ctx,
        Client::Cursor,
        &ctx.root.join(".cursor/hooks.json"),
        undo,
        items,
    );
    plan_generated(
        ctx,
        &ctx.root.join(".cursor/rules/mnemo.mdc"),
        mnemo_engine::guide::cursor_rule(),
        "the rule",
        undo,
        items,
    );
}

/// Antigravity's legacy global MCP file (v0212-2; cleaned up on `--undo`).
fn antigravity_mcp(ctx: &Ctx) -> PathBuf {
    ctx.home
        .join(".gemini")
        .join("config")
        .join("mcp_config.json")
}

/// Antigravity CLI (`agy`) settings file (B2b, REV-022.4). Never touch
/// `~/.gemini/config/config.json`, which Antigravity's Language Server owns.
fn antigravity_cli_settings(ctx: &Ctx) -> PathBuf {
    ctx.home
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json")
}

const ANTIGRAVITY_PLUGIN_MARKER: &str = "written by mnemo onboard";

fn antigravity_plugin_manifest() -> String {
    format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({
            "name": NAME,
            "description": format!("Encrypted single-file project memory ({ANTIGRAVITY_PLUGIN_MARKER})"),
        }))
        .unwrap()
    )
}

/// Antigravity workspace plugin manifest (`.agents/plugins/mnemo/plugin.json`).
fn plan_antigravity_plugin_manifest(ctx: &Ctx, path: &Path, undo: bool, items: &mut Vec<Item>) {
    let lbl = label(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    let ours = old
        .as_deref()
        .is_some_and(|t| t.contains(ANTIGRAVITY_PLUGIN_MARKER));
    let content = antigravity_plugin_manifest();
    match (&old, ours, undo) {
        (None, _, true) => {}
        (Some(_), false, _) => items.push(Item::Note(format!(
            "{lbl}: a file mnemo onboard didn't write is there; left alone"
        ))),
        (Some(_), true, true) => items.push(Item::Remove {
            path: path.to_path_buf(),
        }),
        (Some(t), true, false) if *t == content => items.push(Item::Ok {
            line: format!("{lbl}: already right"),
            what: "the plugin manifest".to_string(),
        }),
        (_, _, false) => {
            let tty = match &old {
                None => (Mark::Add, format!("the plugin manifest ({lbl})")),
                Some(_) => (Mark::Change, format!("the plugin manifest ({lbl})")),
            };
            items.push(Item::Write {
                path: path.to_path_buf(),
                old,
                new: content,
                shown: "+ workspace plugin manifest (mnemo)\n".to_string(),
                tty: vec![tty],
            });
        }
    }
}

/// v0.21.2 (B2b, REV-022.4): Antigravity CLI (`agy`) `permissions.allow` rules
/// in `~/.gemini/antigravity-cli/settings.json`. Never touches
/// `~/.gemini/config/config.json`.
fn plan_antigravity_allow_rules(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let path = antigravity_cli_settings(ctx);
    let lbl = label(ctx, &path);
    let old = match read(&path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if undo && old.is_none() {
        return;
    }
    let text = old.clone().unwrap_or_default();
    let perms_text = match members(&text) {
        Ok(m) => m
            .into_iter()
            .find(|(k, _)| k == "permissions")
            .map(|(_, v)| v),
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    let had_rules = our_rules_matching(perms_text.as_deref(), is_our_agy_rule);
    let rules = if undo {
        Vec::new()
    } else {
        agy_allow_rules(ctx)
    };
    let next_perms = match with_allow_rules_matching(perms_text.as_deref(), &rules, is_our_agy_rule)
    {
        Ok(p) => p,
        Err(e) => return items.push(Item::Note(format!("{lbl}: {e}"))),
    };
    let new = match set_member_raw(&text, "permissions", next_perms) {
        Ok(s) => s,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if undo {
        if had_rules.is_empty() {
            return;
        }
        let shown = format!("- mnemo's {} permissions.allow rules\n", had_rules.len());
        let tty = vec![(Mark::Remove, format!("mnemo's allow rules ({lbl})"))];
        items.push(remove_or_write(&path, old, new, shown, tty));
        return;
    }
    if old.as_deref() == Some(new.as_str()) {
        return items.push(Item::Ok {
            line: format!("{lbl}: the allow rules are already right"),
            what: format!("{} allow rules", rules.len()),
        });
    }
    let added: Vec<&String> = rules.iter().filter(|r| !had_rules.contains(r)).collect();
    let gone = had_rules.iter().filter(|r| !rules.contains(r)).count();
    let mut shown = String::new();
    for r in &added {
        shown.push_str(&format!("+ permissions.allow: {r}\n"));
    }
    if gone > 0 {
        shown.push_str(&format!("- {gone} older mnemo allow rule(s)\n"));
    }
    let tty = vec![(
        if had_rules.is_empty() {
            Mark::Add
        } else {
            Mark::Change
        },
        format!("allow rules for mnemo wait, inbox, ack and its MCP tools ({lbl})"),
    )];
    items.push(Item::Write {
        path,
        old,
        new,
        shown,
        tty,
    });
}

/// v0.23.0 (REV-026.1): Antigravity workspace plugin hooks at plugin root
/// (`.agents/plugins/mnemo/hooks.json`), using top-level named-hook schema
/// `{"mnemo": {"SessionStart": [...], "PreInvocation": [...], "Stop": [...]}}`.
/// Preserves any unrelated user named hooks in the same file; `--undo` removes
/// only `"mnemo"`'s handlers and removes the file if left empty.
fn plan_antigravity_hooks(ctx: &Ctx, path: &Path, undo: bool, items: &mut Vec<Item>) {
    let lbl = label(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if undo && old.is_none() {
        return;
    }
    let text = old.clone().unwrap_or_default();
    let old_mnemo = match member(&text, NAME) {
        Ok(m) => m,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    let (has_any_ours, has_start_hook, has_pre_tool_use, has_user_prompt, has_no_auto_stage) =
        old_mnemo
            .as_ref()
            .map_or((false, false, false, false, false), |h| {
                let mut any = false;
                let mut start = false;
                let mut ptu = false;
                let mut up = false;
                let mut no_auto = false;
                let mut walk = vec![h];
                while let Some(v) = walk.pop() {
                    match v {
                        Value::Object(o) => {
                            if let Some(c) = o.get("command").and_then(Value::as_str) {
                                if is_our_hook(c) {
                                    any = true;
                                    if hook_subcmd(c)
                                        .is_some_and(|s| s.starts_with("session-start"))
                                    {
                                        start = true;
                                    }
                                    if hook_subcmd(c).is_some_and(|s| s.starts_with("pre-tool-use"))
                                    {
                                        ptu = true;
                                    }
                                    if hook_subcmd(c).is_some_and(|s| s.starts_with("user-prompt"))
                                    {
                                        up = true;
                                    }
                                    if c.split_whitespace().any(|t| t == "--no-auto-stage") {
                                        no_auto = true;
                                    }
                                }
                            }
                            walk.extend(o.values());
                        }
                        Value::Array(a) => walk.extend(a.iter()),
                        _ => {}
                    }
                }
                (any, start, ptu, up, no_auto)
            });
    let include_start_hook = match ctx.start_hook {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_start_hook
            } else {
                true
            }
        }
    };
    // RB-028.2: on bare upgrade re-runs of v0.23.0-v0.27.0 Antigravity repos
    // (which had `PreInvocation` (`user-prompt`) but no `PreToolUse`), enable
    // `PreToolUse` whenever `PreInvocation` is present unless the user
    // explicitly passed `--no-guardrails`.
    let include_guardrails = match ctx.guardrails {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_pre_tool_use || has_user_prompt
            } else {
                true
            }
        }
    };
    let include_auto_stage = match ctx.auto_stage {
        Some(b) => b,
        None => !(has_any_ours && has_no_auto_stage),
    };
    let ours: Vec<(String, String, u64)> = if undo {
        Vec::new()
    } else {
        ANTIGRAVITY_EVENTS
            .iter()
            .filter(|(event, _, _)| *event != "session-start" || include_start_hook)
            .filter(|(event, _, _)| *event != "pre-tool-use" || include_guardrails)
            .map(|(event, agy_event, timeout)| {
                (
                    (*agy_event).to_string(),
                    hook_command_with_auto_stage(
                        ctx,
                        Client::Antigravity,
                        event,
                        include_auto_stage,
                    ),
                    *timeout,
                )
            })
            .collect()
    };
    let new_mnemo = antigravity_hooks(old_mnemo.clone(), &ours);
    let empty = new_mnemo.as_object().is_some_and(|o| o.is_empty());
    let new = match set_member(&text, NAME, (!empty).then_some(&new_mnemo)) {
        Ok(t) => t,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if undo {
        if old_mnemo == member(&new, NAME).ok().flatten() {
            return;
        }
        let shown = "- mnemo's hooks\n".to_string();
        let tty = vec![(Mark::Remove, format!("mnemo's hooks ({lbl})"))];
        items.push(remove_or_write(path, old, new, shown, tty));
        return;
    }
    if old.as_deref() == Some(new.as_str()) {
        return items.push(Item::Ok {
            line: format!("{lbl}: the hooks are already right"),
            what: hooks_count(ours.len()),
        });
    }
    let shown = shown_hooks(&old_mnemo, &ours);
    let tty = hook_changes(&old_mnemo, &ours, &lbl);
    items.push(Item::Write {
        path: path.to_path_buf(),
        old,
        new,
        shown,
        tty,
    });
}

/// v0.21.2 (v0212-4, REV-022.3 + REV-022.4) & v0.23.0 (REV-026.1): Antigravity
/// gets a workspace plugin under `.agents/plugins/mnemo/` (`plugin.json`,
/// `mcp_config.json`, and `hooks.json`, `-C <root>` in local scope and pathless
/// in project scope, left out of git in local scope), the always-on rule
/// (`.agents/rules/mnemo.md`), and `agy` CLI allow rules in
/// `~/.gemini/antigravity-cli/settings.json` (never
/// `~/.gemini/config/config.json`). `--undo` removes them plus any legacy
/// onboard entry in `~/.gemini/config/mcp_config.json`.
fn plan_antigravity(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let plugin_dir = ctx.root.join(".agents").join("plugins").join(NAME);
    plan_antigravity_plugin_manifest(ctx, &plugin_dir.join("plugin.json"), undo, items);
    let entry = match ctx.scope {
        Scope::Local => {
            let mut args = vec![
                "-C".to_string(),
                ctx.root.display().to_string(),
                "serve".into(),
                "--mcp".into(),
                "--shared".into(),
            ];
            append_attach_args(ctx, &mut args);
            json!({
                "command": ctx.exe,
                "args": args,
            })
        }
        Scope::Project => json!({
            "command": "mnemo",
            "args": ["serve", "--mcp", "--shared"],
        }),
    };
    plan_server_file(
        ctx,
        &plugin_dir.join("mcp_config.json"),
        &entry,
        false,
        undo,
        items,
    );
    plan_antigravity_hooks(ctx, &plugin_dir.join("hooks.json"), undo, items);
    plan_generated(
        ctx,
        &ctx.root.join(".agents/rules/mnemo.md"),
        mnemo_engine::guide::antigravity_rule(),
        "the rule",
        undo,
        items,
    );
    plan_antigravity_allow_rules(ctx, undo, items);
    // Clean up any legacy v0212-2 onboard entry in `~/.gemini/config/mcp_config.json`
    // on `--undo` without deleting Antigravity's global file.
    if undo {
        let legacy = antigravity_mcp(ctx);
        if let Ok(Some(text)) = read(&legacy) {
            if let Ok(Some(servers)) = member(&text, "mcpServers") {
                if servers.get(NAME).is_some_and(is_our_server) {
                    plan_server_file(ctx, &legacy, &entry, true, true, items);
                }
            }
        }
    }
}

/// Top-level grouped hooks JSON (`{"SessionStart": [{"matcher": "", "hooks": [...]}], ...}`):
/// used by OpenAI Codex (`.codex/hooks.json`, REV-026.2) and Windsurf / Devin
/// Desktop (`.devin/hooks.v1.json`, REV-026.3). Preserves unrelated top-level
/// event keys and user handlers verbatim; deletes the file on `--undo` if left
/// empty.
fn plan_top_level_grouped_hooks(
    ctx: &Ctx,
    client: Client,
    path: &Path,
    events: &[(&str, &str, u64)],
    undo: bool,
    items: &mut Vec<Item>,
) {
    let lbl = label(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if undo && old.is_none() {
        return;
    }
    let text = old.clone().unwrap_or_default();
    let old_val: Option<Value> = if text.trim().is_empty() {
        None
    } else {
        match serde_json::from_str::<Value>(&text) {
            Ok(v) if v.is_object() => Some(v),
            Ok(_) => {
                return items.push(Item::Failed(format!("{lbl}: expected a JSON object")));
            }
            Err(e) => {
                return items.push(Item::Failed(format!(
                    "{lbl}: can't parse it ({e}); nothing was written"
                )));
            }
        }
    };
    let (has_any_ours, has_our_start, has_our_stop, has_our_guardrails, has_no_auto_stage) =
        old_val
            .as_ref()
            .map_or((false, false, false, false, false), |root| {
                let mut any = false;
                let mut start = false;
                let mut stop = false;
                let mut guard = false;
                let mut no_auto = false;
                let mut walk = vec![root];
                while let Some(v) = walk.pop() {
                    match v {
                        Value::Object(o) => {
                            if let Some(c) = o.get("command").and_then(Value::as_str) {
                                if is_our_hook(c) {
                                    any = true;
                                    if hook_subcmd(c)
                                        .is_some_and(|s| s.starts_with("session-start"))
                                    {
                                        start = true;
                                    }
                                    if hook_subcmd(c).is_some_and(|s| s.starts_with("stop")) {
                                        stop = true;
                                    }
                                    if hook_subcmd(c).is_some_and(|s| s.starts_with("pre-tool-use"))
                                    {
                                        guard = true;
                                    }
                                    if c.split_whitespace().any(|t| t == "--no-auto-stage") {
                                        no_auto = true;
                                    }
                                }
                            }
                            walk.extend(o.values());
                        }
                        Value::Array(a) => walk.extend(a.iter()),
                        _ => {}
                    }
                }
                (any, start, stop, guard, no_auto)
            });
    let include_start_hook = match ctx.start_hook {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_our_start
            } else {
                true
            }
        }
    };
    let include_stop = match ctx.wake {
        Some(Wake::Stop) => true,
        Some(Wake::Off) => false,
        None => {
            if has_any_ours {
                has_our_stop
            } else {
                true
            }
        }
    };
    let include_guardrails = match ctx.guardrails {
        Some(b) => b,
        None => {
            if has_any_ours {
                has_our_guardrails
            } else {
                true
            }
        }
    };
    let include_auto_stage = match ctx.auto_stage {
        Some(b) => b,
        None => !(has_any_ours && has_no_auto_stage),
    };
    let ours: Vec<(String, String, u64)> = if undo {
        Vec::new()
    } else {
        events
            .iter()
            .filter(|(ev, _, _)| {
                (*ev != "session-start" || include_start_hook)
                    && (*ev != "stop" || include_stop)
                    && (*ev != "pre-tool-use" || include_guardrails)
            })
            .map(|(ev, name, timeout)| {
                (
                    (*name).to_string(),
                    hook_command_with_auto_stage(ctx, client, ev, include_auto_stage),
                    *timeout,
                )
            })
            .collect()
    };
    // Merge grouped `{"matcher": "", "hooks": [{"type": "command", ...}]}` entries
    // directly at the top level while removing only `is_our_hook` handlers.
    let mut obj = match old_val.clone() {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    for (_, arr) in obj.iter_mut() {
        if let Some(groups) = arr.as_array_mut() {
            for g in groups.iter_mut() {
                if let Some(hs) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                    hs.retain(|h| {
                        !h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(is_our_hook)
                    });
                }
            }
            groups.retain(|g| {
                g.get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|hs| !hs.is_empty())
            });
        }
    }
    obj.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));
    for (event, cmd, timeout) in &ours {
        let matcher = if event == "PreToolUse" {
            guardrail_matcher(client).unwrap_or("")
        } else {
            ""
        };
        let group = json!({
            "matcher": matcher,
            "hooks": [{"type": "command", "command": cmd, "timeout": timeout}]
        });
        if let Some(a) = obj
            .entry(event.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
        {
            a.push(group);
        }
    }
    // Apply per-key updates with `set_member` so unrelated user keys keep their
    // original order and formatting verbatim.
    let mut new = if text.trim().is_empty() {
        "{}\n".to_string()
    } else {
        text.clone()
    };
    let existing_keys: Vec<String> = old_val
        .as_ref()
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    for k in &existing_keys {
        let updated = obj.get(k);
        if old_val.as_ref().and_then(|v| v.get(k)) != updated {
            new = match set_member(&new, k, updated) {
                Ok(t) => t,
                Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
            };
        }
    }
    for (event, _, _) in &ours {
        if !existing_keys.contains(event) {
            if let Some(v) = obj.get(event) {
                new = match set_member(&new, event, Some(v)) {
                    Ok(t) => t,
                    Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
                };
            }
        }
    }
    if undo {
        let new_val: Option<Value> = serde_json::from_str(&new).ok();
        if old_val == new_val {
            return;
        }
        let shown = "- mnemo's hooks\n".to_string();
        let tty = vec![(Mark::Remove, format!("mnemo's hooks ({lbl})"))];
        items.push(remove_or_write(path, old, new, shown, tty));
        return;
    }
    if old.as_deref() == Some(new.as_str()) {
        return items.push(Item::Ok {
            line: format!("{lbl}: the hooks are already right"),
            what: hooks_count(ours.len()),
        });
    }
    let shown = shown_hooks(&old_val, &ours);
    let tty = hook_changes(&old_val, &ours, &lbl);
    items.push(Item::Write {
        path: path.to_path_buf(),
        old,
        new,
        shown,
        tty,
    });
}

/// v0.23.0 (REV-026.2): OpenAI Codex `[mcp_servers.mnemo]` in
/// `.codex/config.toml` via our strict section-scoped comment-preserving TOML
/// block editor. NEVER touches `[hooks.state]`.
fn plan_codex_toml(ctx: &Ctx, path: &Path, entry: &Value, undo: bool, items: &mut Vec<Item>) {
    let lbl = label(ctx, path);
    let old = match read(path) {
        Ok(o) => o,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    let text = old.clone().unwrap_or_default();
    let existing = match mi::toml_mcp::read_server(&text, NAME) {
        Ok(v) => v,
        Err(e) => return items.push(Item::Failed(format!("{lbl}: {e}"))),
    };
    if let Some(e) = &existing {
        if !is_our_server(e) {
            return items.push(Item::Note(format!(
                "{lbl}: a server named {NAME} that isn't mnemo's is there; left alone"
            )));
        }
    }
    if undo {
        if existing.is_none() {
            return;
        }
        match mi::toml_mcp::remove_server(&text, NAME) {
            Ok(new) if new.trim().is_empty() => items.push(Item::Remove {
                path: path.to_path_buf(),
            }),
            Ok(new) => items.push(Item::Write {
                path: path.to_path_buf(),
                old,
                new,
                shown: format!("- [mcp_servers.{NAME}]\n"),
                tty: vec![(Mark::Remove, format!("the MCP server ({lbl})"))],
            }),
            Err(e) => items.push(Item::Failed(format!("{lbl}: {e}"))),
        }
        return;
    }
    if existing.as_ref().is_some_and(|e| same_server(e, entry)) {
        return items.push(Item::Ok {
            line: format!("{lbl}: the MCP server is already right"),
            what: format!("the MCP server ({lbl})"),
        });
    }
    match mi::toml_mcp::merge_server(&text, NAME, entry) {
        Ok((new, previous)) => {
            let shown = mi::shown_change_with(&text, "mcp_servers", NAME, &previous, entry, true);
            let mark = if existing.is_some() {
                Mark::Change
            } else {
                Mark::Add
            };
            items.push(Item::Write {
                path: path.to_path_buf(),
                old,
                new,
                shown,
                tty: vec![(mark, format!("the MCP server ({lbl})"))],
            });
        }
        Err(e) => items.push(Item::Failed(format!("{lbl}: {e}"))),
    }
}

/// v0.23.0 (REV-026.2): OpenAI Codex gets `[mcp_servers.mnemo]` in
/// `.codex/config.toml` and top-level grouped hooks in `.codex/hooks.json`.
/// NEVER writes `[hooks.state]` SHA-256 trust hashes and NEVER edits `AGENTS.md`.
fn plan_codex(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let entry = match ctx.scope {
        Scope::Local => {
            let mut args = vec![
                "-C".to_string(),
                ctx.root.display().to_string(),
                "serve".into(),
                "--mcp".into(),
                "--shared".into(),
            ];
            append_attach_args(ctx, &mut args);
            json!({
                "command": ctx.exe,
                "args": args,
                "startup_timeout_sec": 10,
                "tool_timeout_sec": 60,
            })
        }
        Scope::Project => json!({
            "command": "mnemo",
            "args": ["serve", "--mcp", "--shared"],
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 60,
        }),
    };
    plan_codex_toml(
        ctx,
        &ctx.root.join(".codex/config.toml"),
        &entry,
        undo,
        items,
    );
    plan_top_level_grouped_hooks(
        ctx,
        Client::Codex,
        &ctx.root.join(".codex/hooks.json"),
        &CODEX_EVENTS,
        undo,
        items,
    );
}

/// v0.23.0 (REV-026.3): VS Code / GitHub Copilot gets `.vscode/mcp.json`
/// (root key `"servers"`, explicit `"type": "stdio"`, avoiding `.mcp.json`
/// collision with Claude Code) and `.github/instructions/mnemo.instructions.md`
/// (YAML frontmatter `applyTo: "**"`, never touching `.github/copilot-instructions.md`
/// and deferring preview `.github/hooks/`).
fn plan_vscode(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let mut args = vec![
        "-C".to_string(),
        "${workspaceFolder}".into(),
        "serve".into(),
        "--mcp".into(),
        "--shared".into(),
    ];
    append_attach_args(ctx, &mut args);
    let entry = json!({
        "type": "stdio",
        "command": command(ctx),
        "args": args,
    });
    plan_server_file_under(
        ctx,
        &ctx.root.join(".vscode/mcp.json"),
        "servers",
        &entry,
        false,
        undo,
        items,
    );
    plan_generated(
        ctx,
        &ctx.root.join(".github/instructions/mnemo.instructions.md"),
        mnemo_engine::guide::vscode_instructions(),
        "the instructions",
        undo,
        items,
    );
}

/// v0.23.0 (REV-026.3): Windsurf / Devin Desktop gets
/// `.devin/mcp_config.local.json` (local) or `.devin/mcp_config.json` (project),
/// `.devin/rules/mnemo.md` (`trigger: always_on`), and top-level
/// `.devin/hooks.v1.json`.
fn plan_devin(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let (mcp_path, entry) = match ctx.scope {
        Scope::Local => {
            let mut args = vec![
                "-C".to_string(),
                ctx.root.display().to_string(),
                "serve".into(),
                "--mcp".into(),
                "--shared".into(),
            ];
            append_attach_args(ctx, &mut args);
            (
                ctx.root.join(".devin/mcp_config.local.json"),
                json!({
                    "type": "stdio",
                    "command": ctx.exe,
                    "args": args,
                }),
            )
        }
        Scope::Project => (
            ctx.root.join(".devin/mcp_config.json"),
            json!({
                "type": "stdio",
                "command": "mnemo",
                "args": ["serve", "--mcp", "--shared"],
            }),
        ),
    };
    plan_server_file(ctx, &mcp_path, &entry, false, undo, items);
    plan_generated(
        ctx,
        &ctx.root.join(".devin/rules/mnemo.md"),
        mnemo_engine::guide::devin_rule(),
        "the rule",
        undo,
        items,
    );
    plan_top_level_grouped_hooks(
        ctx,
        Client::Devin,
        &ctx.root.join(".devin/hooks.v1.json"),
        &DEVIN_EVENTS,
        undo,
        items,
    );
}

/// v0.23.0 (REV-026.5): Gemini CLI is MCP-only (no hooks, never edits
/// `GEMINI.md`), merging `mcpServers.mnemo` into `.gemini/settings.json`.
fn plan_gemini_cli(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let entry = match ctx.scope {
        Scope::Local => {
            let mut args = vec![
                "-C".to_string(),
                ctx.root.display().to_string(),
                "serve".into(),
                "--mcp".into(),
                "--shared".into(),
            ];
            append_attach_args(ctx, &mut args);
            json!({
                "type": "stdio",
                "command": ctx.exe,
                "args": args,
            })
        }
        Scope::Project => json!({
            "type": "stdio",
            "command": "mnemo",
            "args": ["serve", "--mcp", "--shared"],
        }),
    };
    plan_server_file(
        ctx,
        &ctx.root.join(".gemini/settings.json"),
        &entry,
        false,
        undo,
        items,
    );
}

/// v0.29.2 (REV-040.1): T3 Code is MCP-only, writing a strictly pathless
/// canonical `McpServerConfig` under `mcpServers.mnemo` in environment-wide
/// `${T3CODE_HOME:-~/.t3}/userdata/settings.json`. Never passes `-C <repo>` or
/// a repo `.mnemo` path (every T3 Code worktree resolves its own
/// `<git-common-dir>/mnemo/project.mnemo`), always uses the running binary's
/// absolute path (Electron GUI launches may omit `~/.local/bin` from PATH),
/// and never deletes `settings.json` on `--undo` (`keep = true`).
fn plan_t3code(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let mut args = vec!["serve".to_string(), "--mcp".into(), "--shared".into()];
    append_attach_args(ctx, &mut args);
    let entry = json!({
        "enabled": true,
        "transport": {
            "type": "stdio",
            "command": ctx.exe,
            "args": args,
            "env": [],
        },
    });
    let path = mi::t3code_settings_path(&ctx.home);
    plan_server_file(ctx, &path, &entry, true, undo, items);
}

/// `.git/info/exclude`'s block: the work-tree files written for this user.
fn plan_exclude(ctx: &Ctx, undo: bool, items: &mut Vec<Item>) {
    let Some(common) = ctx.common.as_deref() else {
        return;
    };
    let path = project::exclude_path(common);
    let old = read(&path).ok().flatten();
    let text = old.clone().unwrap_or_default();
    let mut lines = Vec::new();
    if !undo && ctx.scope == Scope::Local {
        let mut merged_into = Vec::new();
        for it in items.iter() {
            let (p, created) = match it {
                Item::Write { path, old, .. } => (path, old.is_none()),
                _ => continue,
            };
            if !p.starts_with(&ctx.root) || p.starts_with(common) {
                continue;
            }
            if project::tracked(&ctx.root, p) {
                continue;
            }
            // Only the files onboard creates (RB-011.5 item 4): a file of
            // the user's it merges into stays visible to git, with a line.
            let Some(l) = project::exclude_line(&ctx.root, p) else {
                continue;
            };
            if created {
                lines.push(l);
            } else if !text.lines().any(|have| have == l) {
                merged_into.push(rel(ctx, p));
            }
        }
        for f in merged_into {
            items.push(Item::Note(format!(
                "{f} now holds a path on this machine: don't commit it"
            )));
        }
        // Already listed, from an earlier run.
        if lines.is_empty() {
            return;
        }
    }
    let new = project::with_excluded(&text, &lines);
    if new == text {
        return;
    }
    let shown = if undo {
        "- mnemo onboard's block\n".to_string()
    } else {
        lines.iter().map(|l| format!("+ {l}\n")).collect()
    };
    let label = rel(ctx, &path);
    let tty = if undo {
        (Mark::Remove, format!("mnemo onboard's block ({label})"))
    } else {
        (
            Mark::Add,
            format!(
                "{} file{} left out of git ({label})",
                lines.len(),
                if lines.len() == 1 { "" } else { "s" }
            ),
        )
    };
    items.push(Item::Write {
        path,
        old,
        new,
        shown,
        tty: vec![tty],
    });
}

// --- The brain and the model ------------------------------------------------------

/// Whether the brain's key opens it here: where the key came from, in a
/// few words, or the message to stop with.
fn check_brain(brain: &Path) -> Result<String, String> {
    use mnemo_engine::keys::{self, Resolution, Secret};
    let passphrase =
        keys::file_info(brain).is_ok_and(|i| matches!(i.kind, keys::SecretKind::Passphrase));
    let unlock = if passphrase {
        // A passphrase brain has no recovery code (RB-011.5 item 8).
        format!(
            "this brain is opened with a passphrase, and none is available here: set \
             MNEMO_PASSPHRASE for this command, or move the brain to a key with `mnemo rekey \
             --new-key` (brain: {})",
            brain.display()
        )
    } else {
        format!(
            "this brain's key isn't on this machine: run `mnemo unlock` with its recovery code \
             (brain: {})",
            brain.display()
        )
    };
    let store = keys::default_store();
    let (secret, source) =
        match keys::resolve(brain, store.as_deref(), keys::SERVER_COMMAND_TIMEOUT) {
            Ok(Resolution::Found(r)) => (r.secret, r.source),
            _ => return Err(unlock),
        };
    let from = key_source(&source);
    let mut opts = mnemo_engine::SharedOptions::default();
    opts.deadline = std::time::Duration::from_secs(10);
    let r = match &secret {
        Secret::Passphrase(p) => mnemo_engine::Mnemo::open_read_only_waiting(brain, p, opts),
        Secret::Key(k) => mnemo_engine::Mnemo::open_read_only_waiting_with_key(brain, k, opts),
    };
    r.map(|_| from).map_err(|e| match e {
        mnemo_engine::MnemoError::Locked { .. } => format!("the brain is busy: {e}"),
        _ => unlock,
    })
}

/// Where a brain's secret came from, in a few words: never the secret, and
/// of a key file only its name.
fn key_source(source: &mnemo_engine::keys::Source) -> String {
    use mnemo_engine::keys::Source;
    match source {
        Source::Store(_) => "key found in your keychain".into(),
        Source::EnvKey => "key from MNEMO_KEY".into(),
        Source::KeyFile(p) => match p.file_name() {
            Some(n) => format!("key from the file {}", n.to_string_lossy()),
            None => "key from MNEMO_KEY_FILE".into(),
        },
        Source::KeyCommand => "key from MNEMO_KEY_COMMAND".into(),
        Source::EnvPassphrase => "passphrase from MNEMO_PASSPHRASE".into(),
    }
}

/// Whether Claude Code has recorded this folder as trusted: `~/.claude.json`'s
/// `projects[<root>].hasTrustDialogAccepted`, read and nothing else from the
/// file. `None` when the file or the field is missing or unreadable.
fn claude_trusted(ctx: &Ctx) -> Option<bool> {
    let text = std::fs::read_to_string(ctx.home.join(".claude.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("projects")?
        .get(ctx.root.to_string_lossy().as_ref())?
        .get("hasTrustDialogAccepted")?
        .as_bool()
}

/// The model's plan item.
fn plan_model(no_model: bool, undo: bool, items: &mut Vec<Item>) {
    if undo {
        return;
    }
    #[cfg(feature = "embed-candle")]
    {
        use mnemo_engine::builtin;
        if no_model {
            items.push(Item::Skip(
                "model: skipped (--no-model); recall is keyword-only and the hooks save nothing \
                 until `mnemo embedder install`"
                    .into(),
            ));
        } else if builtin::is_installed() {
            items.push(Item::Ok {
                line: "model: installed".into(),
                what: "the built-in model (installed)".into(),
            });
        } else {
            items.push(Item::InstallModel(builtin::human_size(
                builtin::download_size(),
            )));
        }
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        let _ = no_model;
        items.push(Item::Note(
            "model: this build of mnemo has no built-in embedder; recall is keyword-only and the \
             hooks save nothing"
                .into(),
        ));
    }
}

/// Create the brain with a generated key in the keychain, and show its
/// recovery code under the display rule. Returns whether the code was
/// shown and confirmed.
fn create_brain(brain: &Path, say: Option<&str>, human: &mut Vec<String>) -> Result<(), String> {
    use mnemo_engine::keys;
    use mnemo_engine::{Memory, MnemoConfig};
    let store = keys::default_store().ok_or_else(no_keychain)?;
    store
        .check_available()
        .map_err(|e| format!("{} ({e})", no_keychain()))?;
    mnemo_engine::workspaces::create_brain_parent_dir(brain)?;
    let cfg = MnemoConfig {
        dimensions: 384,
        ..Default::default()
    };
    let mut manifest = |db: &mut mnemo_engine::Mnemo| -> mnemo_engine::Result<()> {
        db.remember(Memory::scaffold_manifest(384))?;
        db.flush()
    };
    let label = brain.display().to_string();
    let mut persist = |salt: &[u8; 16], key: &[u8; 32]| {
        let entry = keys::StoredSecret::Key(zeroize::Zeroizing::new(*key));
        keys::store_and_check(&*store, salt, &entry, &label)
    };
    let key = keys::create_generated(brain, cfg, &mut manifest, &mut persist)
        .map_err(|e| e.to_string())?;
    if let Some(shown) = say {
        println!(
            "created {} with a generated key, kept in {}",
            shown,
            store.describe()
        );
    }
    let code = keys::recovery::encode(&key);
    match keys::display::refusal_reason() {
        None => match show_and_confirm(&code) {
            Ok(true) => {}
            Ok(false) => human.push(
                "the recovery code wasn't confirmed: run `mnemo recovery-code` in a terminal of \
                 your own and write it down"
                    .into(),
            ),
            Err(e) => human.push(format!(
                "the recovery code couldn't be shown ({e}): run `mnemo recovery-code` in a \
                 terminal of your own and write it down"
            )),
        },
        Some(_) => human.push(
            "back up the recovery code: run `mnemo recovery-code` in a terminal of your own (not \
             through an agent's shell) and write it down"
                .into(),
        ),
    }
    Ok(())
}

fn no_keychain() -> String {
    "no keychain is available here, so onboard can't keep the brain's key; nothing was created. \
     Make the brain yourself with `mnemo init --ask-passphrase` or `mnemo init --key-file <PATH>`, \
     then run `mnemo onboard` again"
        .into()
}

/// Show the code, then ask for its last group back, up to three times.
fn show_and_confirm(code: &str) -> std::io::Result<bool> {
    use mnemo_engine::keys::display;
    let last = code.rsplit('-').next().unwrap_or("").to_ascii_uppercase();
    for _ in 0..3 {
        display::show(code)?;
        let answer = display::ask_hidden(
            "To check you wrote it down, type the code's last group (five characters): ",
        )?;
        let answer: String = answer
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_uppercase();
        if answer == last {
            return Ok(true);
        }
        eprintln!("that isn't the last group; here's the code again");
    }
    Ok(false)
}

/// The line that deletes this brain's keychain entry, for this OS.
fn keychain_delete_line(brain: &Path) -> Option<String> {
    use mnemo_engine::keys;
    let info = keys::file_info(brain).ok()?;
    let account = keys::hex(&info.salt);
    let service = keys::KEYCHAIN_SERVICE;
    Some(if cfg!(target_os = "macos") {
        format!("security delete-generic-password -s {service} -a {account}")
    } else if cfg!(windows) {
        format!("cmdkey /delete:{account}.{service}")
    } else {
        format!("secret-tool clear service {service} username {account}")
    })
}

// --- Running it ------------------------------------------------------------------

fn context(o: &Opts) -> Result<Ctx, String> {
    let (start, _) = project::start_dir(o.moved)?;
    let (root, common, in_ws, existing_bound, inherited_from_main, default_local) = if let Ok(tl) =
        project::toplevel(&start)
    {
        let common = project::common_dir(&tl)?;
        let git_brain = common.join(project::DIR).join(project::FILE);
        project::refuse_link(&git_brain)?;
        let migrated = mnemo_engine::find_migrated_git_workspace_brain(&tl)?;
        let in_ws = if git_brain.is_file() {
            Some(git_brain.clone())
        } else {
            migrated
        };
        let existing_binding =
            mnemo_engine::workspaces::lookup_git_workspace_binding(&tl, &common)?;
        let existing_bound = existing_binding.as_ref().map(|(_, b)| b.clone());
        mnemo_engine::workspaces::check_dual_brain_conflict(
            &tl,
            in_ws.as_deref(),
            existing_bound.as_deref(),
        )?;
        let inherited_from_main = existing_binding.as_ref().and_then(|(bound_ws, b)| {
            (mnemo_engine::workspaces::canonicalize_allowing_missing(bound_ws)
                != mnemo_engine::workspaces::canonicalize_allowing_missing(&tl))
            .then(|| (bound_ws.clone(), b.clone()))
        });
        (
            tl,
            Some(common),
            in_ws,
            existing_bound,
            inherited_from_main,
            git_brain,
        )
    } else if let Some((ws_root, found_brain)) = mnemo_engine::find_non_git_workspace_brain(&start)?
    {
        let existing_bound = mnemo_engine::workspaces::lookup_exact(&ws_root)?;
        let in_ws = mnemo_engine::find_in_workspace_dot_brain(&ws_root)?;
        (ws_root, None, in_ws, existing_bound, None, found_brain)
    } else {
        if mnemo_engine::is_home_or_root(&start) {
            return Err(format!(
                "refusing to run `mnemo onboard` at {} (home directory or filesystem root); \
                     run it inside a project folder, or use `mnemo init --personal` for \
                     ~/.mnemo/personal.mnemo",
                start.display()
            ));
        }
        let ws_root = std::fs::canonicalize(&start)
            .map(project::plain)
            .unwrap_or_else(|_| start.clone());
        let default_local = ws_root.join(project::WORKSPACE_DIR).join(project::FILE);
        project::refuse_link(&default_local)?;
        (ws_root, None, None, None, None, default_local)
    };

    let (brain, bind, bound_in_registry) = if let Some(ref raw_brain) = o.brain {
        if mnemo_engine::is_home_or_root(&root) {
            return Err(format!(
                "refusing to bind {} (home directory or filesystem root) in \
                 ~/.mnemo/workspaces.json",
                root.display()
            ));
        }
        let expanded = mnemo_engine::workspaces::expand_tilde(raw_brain)?;
        let abs = if expanded.is_absolute() {
            expanded
        } else {
            start.join(expanded)
        };
        project::refuse_link(&abs)?;
        if std::fs::symlink_metadata(&abs).is_ok_and(|m| m.is_dir()) {
            return Err(format!(
                "{} is a directory; pass a brain file path such as {}",
                abs.display(),
                abs.join("project.mnemo").display()
            ));
        }
        mnemo_engine::workspaces::validate_non_synced_brain_path(&abs)?;
        let target = mnemo_engine::workspaces::canonicalize_allowing_missing(&abs);
        if let Some(ref existing) = in_ws {
            if mnemo_engine::workspaces::canonicalize_allowing_missing(existing) != target {
                return Err(format!(
                    "workspace {} already has an in-workspace brain at {}; refusing to bind a \
                     second brain at {}. Run `mnemo brain move {}` to relocate it cleanly, or \
                     move/remove the existing brain first",
                    root.display(),
                    existing.display(),
                    target.display(),
                    target.display()
                ));
            }
        }
        if let Some((ref main_root, ref main_brain)) = inherited_from_main {
            if mnemo_engine::workspaces::canonicalize_allowing_missing(main_brain) != target {
                return Err(format!(
                    "main checkout {} already binds {} in ~/.mnemo/workspaces.json; refusing to \
                     bind linked worktree {} to a different brain ({}). Run `mnemo brain move {}` \
                     to relocate the shared brain cleanly, or unbind {} first",
                    main_root.display(),
                    main_brain.display(),
                    root.display(),
                    target.display(),
                    target.display(),
                    main_root.display()
                ));
            }
        }
        let already_bound = existing_bound
            .as_deref()
            .is_some_and(|b| mnemo_engine::workspaces::canonicalize_allowing_missing(b) == target);
        (
            target,
            Some(BindPlan {
                cloud_notice: None,
                already_bound,
            }),
            true,
        )
    } else if o.undo {
        let b = existing_bound.clone().or(in_ws).unwrap_or(default_local);
        (b, None, existing_bound.is_some())
    } else if let Some(b) = existing_bound {
        (b, None, true)
    } else if let Some(b) = in_ws {
        (b, None, false)
    } else if let Some(synced_msg) = mnemo_engine::workspaces::classify_synced_path(&root) {
        let local_brain = mnemo_engine::workspaces::default_local_brain_path_for(&root)?;
        project::refuse_link(&local_brain)?;
        let reason = synced_msg
            .strip_prefix("refuse: ")
            .or_else(|| synced_msg.strip_prefix("warn: "))
            .unwrap_or(&synced_msg);
        let notice = format!(
            "cloud-synced folder detected ({reason}): placing brain locally at {} and binding in \
             ~/.mnemo/workspaces.json so workspace files stay cloud-synced",
            local_brain.display()
        );
        (
            local_brain,
            Some(BindPlan {
                cloud_notice: Some(notice),
                already_bound: false,
            }),
            true,
        )
    } else {
        (default_local, None, false)
    };

    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(project::plain)
        .map_err(|e| format!("can't find this mnemo's path: {e}"))?
        .to_string_lossy()
        .into_owned();
    Ok(Ctx {
        root,
        common,
        brain,
        bind,
        bound_in_registry,
        exe,
        home: mi::home()?,
        scope: o.scope,
        budget: o.hook_budget.map(|b| b.min(super::hook::BUDGET_MAX)),
        plugin: o.plugin,
        wake: o.wake,
        guardrails: o.guardrails,
        start_hook: o.start_hook,
        auto_stage: o.auto_stage,
        attaches: Vec::new(),
    })
}

/// VS Code's per-user configuration directory on this OS.
fn vscode_user_dir(ctx: &Ctx) -> PathBuf {
    if cfg!(target_os = "macos") {
        ctx.home.join("Library/Application Support/Code")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.home.clone())
            .join("Code")
    } else {
        ctx.home.join(".config/Code")
    }
}

/// The clients to wire: those given, else those found.
fn clients(o: &Opts, ctx: &Ctx) -> Vec<Target> {
    if !o.clients.is_empty() {
        return o.clients.clone();
    }
    let mut out = Vec::new();
    if mi::on_path("claude").is_some() || ctx.home.join(".claude").is_dir() {
        out.push(Target::ClaudeCode);
    }
    if mi::on_path("cursor").is_some() || ctx.home.join(".cursor").is_dir() {
        out.push(Target::Cursor);
    }
    // `~/.gemini` alone is Gemini CLI's too; `antigravity` under it is the
    // app's own.
    if mi::on_path("agy").is_some() || ctx.home.join(".gemini").join("antigravity").is_dir() {
        out.push(Target::Antigravity);
    }
    // OpenAI Codex (REV-026.2): CODEX_HOME, ~/.codex/, .codex/, or codex on PATH.
    if std::env::var_os("CODEX_HOME").is_some_and(|v| !v.is_empty())
        || ctx.home.join(".codex").is_dir()
        || ctx.root.join(".codex").is_dir()
        || mi::on_path("codex").is_some()
    {
        out.push(Target::Codex);
    }
    // VS Code / Copilot (REV-026.3): .vscode/, code on PATH, or VS Code user dir.
    if ctx.root.join(".vscode").is_dir()
        || mi::on_path("code").is_some()
        || vscode_user_dir(ctx).is_dir()
    {
        out.push(Target::Vscode);
    }
    // Windsurf / Devin Desktop (REV-026.3): .devin/, ~/.config/devin/ (or %APPDATA%\devin),
    // devin on PATH, with legacy .windsurf/ or ~/.codeium/windsurf/ fallback only when present.
    if ctx.root.join(".devin").is_dir()
        || mi::devin_user_dir(&ctx.home).is_dir()
        || mi::on_path("devin").is_some()
        || ctx.root.join(".windsurf").is_dir()
        || ctx.home.join(".codeium").join("windsurf").is_dir()
    {
        out.push(Target::Devin);
    }
    // Gemini CLI (REV-026.5): STRICT non-Antigravity detection — ONLY gemini on PATH,
    // .gemini/settings.json, or ~/.gemini/settings.json (NEVER ~/.gemini/ alone!).
    if mi::on_path("gemini").is_some()
        || ctx.root.join(".gemini").join("settings.json").is_file()
        || ctx.home.join(".gemini").join("settings.json").is_file()
    {
        out.push(Target::GeminiCli);
    }
    // T3 Code (v0.29.2, REV-040.1): STRICT auto-detection — ONLY when
    // `${T3CODE_HOME:-~/.t3}/userdata` already exists (NEVER create `~/.t3`
    // implicitly unless `--client t3code` / `t3` / `t3-code` is explicitly passed).
    if mi::t3code_home(&ctx.home).join("userdata").is_dir() {
        out.push(Target::T3Code);
    }
    out
}

fn interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Print the plan.
fn show(ctx: &Ctx, items: &[Item], undo: bool) {
    println!(
        "mnemo onboard{}: {} ({} scope)",
        if undo { " --undo" } else { "" },
        ctx.root.display(),
        ctx.scope.word()
    );
    for it in items {
        match it {
            Item::CreateBrain => println!(
                "- brain: create {} with a generated key, kept in the keychain",
                rel(ctx, &ctx.brain)
            ),
            Item::BindWorkspace { cloud_notice } => {
                if let Some(notice) = cloud_notice {
                    println!("- {notice}");
                }
                println!(
                    "- workspace binding: bind {} -> {} in ~/.mnemo/workspaces.json",
                    ctx.root.display(),
                    ctx.brain.display()
                );
            }
            Item::CreatePersonalBrain(p, _) => println!(
                "- personal brain: create {} (0700 dir, generated key in keychain)",
                tilde(ctx, p)
            ),
            Item::BrainOk(_) => println!("- brain: {} (its key opens it)", rel(ctx, &ctx.brain)),
            Item::InstallModel(size) => println!("- model: install the built-in model ({size})"),
            Item::Bootstrap(preview) => {
                println!("- bootstrap: {}", bootstrap_preview_summary(preview));
            }
            Item::Note(n) | Item::Failed(n) | Item::Skip(n) => println!("- {n}"),
            Item::Ok { line, .. } => println!("- {line}"),
            Item::Write {
                path,
                old,
                new,
                shown,
                ..
            } => {
                if old.as_deref() == Some(new.as_str()) {
                    continue;
                }
                let verb = if old.is_some() { "update" } else { "create" };
                match through_link(path) {
                    Some(t) => println!(
                        "- {verb} {} (through its link, in {})",
                        label(ctx, path),
                        t.display()
                    ),
                    None => println!("- {verb} {}", label(ctx, path)),
                }
                for l in shown.lines() {
                    println!("    {l}");
                }
            }
            Item::Remove { path } => println!("- remove {}", label(ctx, path)),
            Item::Claude { args, what, .. } => {
                // The entry carries no secret; its env (none) is masked anyway.
                println!("- Claude Code: {what}: claude {}", shell_words(args));
            }
        }
    }
}

// --- At a terminal (ONBOARD-UX) ------------------------------------------------------

/// Whether a person reads the output: stdout is a terminal. (A dev-hooks
/// A tag's width with its brackets and the space after it: wrapped text
/// lines up under the text, not the tag.
const TAG_WIDTH: usize = 10;

/// `[ TAG ] <Section>: <text>`, using the shared `term::Pen`.
fn format_tagged(pen: &crate::term::Pen, m: Mark, section: Section, text: &str) -> String {
    pen.line(
        &format!("{} ", pen.bracket_tag(m.tag(), m.tone())),
        TAG_WIDTH,
        &format!("{}: {text}", section.title()),
    )
}

/// `p` with the home directory as `~`.
fn tilde(ctx: &Ctx, p: &Path) -> String {
    match p.strip_prefix(&ctx.home) {
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => p.display().to_string(),
    }
}

/// What a person sees for one item.
fn tty_lines(ctx: &Ctx, it: &Item) -> Vec<(Mark, String)> {
    // The section already says "Model".
    let model = |n: &str| {
        let n = n.replacen(
            "model: skipped (--no-model)",
            "the built-in model (--no-model)",
            1,
        );
        n.strip_prefix("model: ").unwrap_or(&n).to_string()
    };
    match it {
        Item::CreateBrain => vec![(
            Mark::Add,
            format!(
                "{} (a generated key, kept in the keychain)",
                rel(ctx, &ctx.brain)
            ),
        )],
        Item::BindWorkspace { cloud_notice } => {
            let mut v = Vec::new();
            if let Some(notice) = cloud_notice {
                v.push((Mark::Add, notice.clone()));
            }
            v.push((
                Mark::Add,
                format!(
                    "bind {} -> {} in ~/.mnemo/workspaces.json",
                    tilde(ctx, &ctx.root),
                    tilde(ctx, &ctx.brain)
                ),
            ));
            v
        }
        Item::CreatePersonalBrain(p, _) => vec![(
            Mark::Add,
            format!(
                "personal brain {} (generated key, kept in the keychain)",
                tilde(ctx, p)
            ),
        )],
        Item::BrainOk(from) => vec![(Mark::Same, format!("{} ({from})", rel(ctx, &ctx.brain)))],
        Item::InstallModel(size) => {
            vec![(Mark::Add, format!("the built-in model ({size} download)"))]
        }
        Item::Bootstrap(preview) => {
            vec![(Mark::Add, bootstrap_preview_summary(preview))]
        }
        Item::Note(n) => vec![(Mark::Warn, model(n))],
        Item::Failed(n) => vec![(Mark::Failed, n.clone())],
        Item::Skip(n) => vec![(Mark::Skip, model(n))],
        Item::Ok { what, .. } => vec![(Mark::Same, what.clone())],
        Item::Write { old, new, tty, .. } => {
            if old.as_deref() == Some(new.as_str()) {
                Vec::new()
            } else {
                tty.clone()
            }
        }
        Item::Remove { path } => vec![(Mark::Remove, label(ctx, path))],
        Item::Claude { tty, .. } => tty.iter().cloned().collect(),
    }
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// One line of a person's view; `collapsed` is a client's already-right
/// items in one line.
struct ViewLine {
    mark: Mark,
    text: String,
    collapsed: bool,
}

/// A person's view, by section: each item's lines (after the writes, as
/// its outcome says), with a client's already-right ones in one line.
fn view_lines(
    ctx: &Ctx,
    items: &[Item],
    sections: &[(Section, usize)],
    outcomes: Option<&[Outcome]>,
) -> Vec<(Section, Vec<ViewLine>)> {
    let mut out = Vec::new();
    for (i, (section, start)) in sections.iter().enumerate() {
        let end = sections.get(i + 1).map_or(items.len(), |(_, e)| *e);
        let mut lines = Vec::new();
        let mut same = Vec::new();
        for (k, it) in items.iter().enumerate().take(end).skip(*start) {
            let mut base = tty_lines(ctx, it);
            if let (Some(oc), true) = (outcomes, it.is_change()) {
                // What was already right stays so; the rest is as it went.
                let changed = |m: Mark| m != Mark::Same;
                match &oc[k] {
                    Outcome::Done => {}
                    Outcome::Failed(why) => {
                        if !base.iter().any(|(m, _)| changed(*m)) {
                            base.push((Mark::Failed, why.clone()));
                        }
                        for (m, t) in base.iter_mut().filter(|(m, _)| changed(*m)) {
                            *m = Mark::Failed;
                            *t = format!("{t}: {why}");
                        }
                    }
                    Outcome::NotRun => {
                        for (m, _) in base.iter_mut().filter(|(m, _)| changed(*m)) {
                            *m = Mark::Skip;
                        }
                    }
                }
            }
            for (mark, text) in base {
                // The brain, model, and bootstrap each say it plainly.
                if mark == Mark::Same
                    && !matches!(
                        section,
                        Section::Brain | Section::Model | Section::Bootstrap
                    )
                {
                    same.push(text);
                } else {
                    lines.push(ViewLine {
                        mark,
                        text,
                        collapsed: false,
                    });
                }
            }
        }
        if !same.is_empty() {
            lines.push(ViewLine {
                mark: Mark::Same,
                text: and_list(&same),
                collapsed: true,
            });
        }
        out.push((*section, lines));
    }
    out
}

/// The tagged lines: what's true or done.
fn show_tags(view: &[(Section, Vec<ViewLine>)], pen: &crate::term::Pen) {
    for (section, lines) in view {
        for l in lines {
            let text = if l.collapsed {
                format!("{} already right", l.text)
            } else {
                l.text.clone()
            };
            println!("{}", format_tagged(pen, l.mark, *section, &text));
        }
    }
}

/// The plan before a write, untagged and in the future tense, by section.
fn show_plan(view: &[(Section, Vec<ViewLine>)], pen: &crate::term::Pen) {
    for (section, lines) in view {
        if lines.is_empty() {
            continue;
        }
        println!("{}", section.title());
        for l in lines {
            // Wrapped under its text, like a tagged line.
            let lead = format!("  {}: ", l.mark.verb());
            println!("{}", pen.line(&lead, lead.len(), &l.text));
        }
    }
}

/// After the writes, for a person at a terminal: "Done" in one line, then
/// "Next" when there's a step, then the guide's pointer.
#[allow(clippy::too_many_arguments)]
fn summary_tty(
    ctx: &Ctx,
    o: &Opts,
    done: &[Done],
    human: &[String],
    restart: &[&str],
    t3code_wired: bool,
    clients: &[Target],
    brain_created: bool,
    bootstrap_out: Option<&super::import_cmd::BootstrapOutcome>,
) {
    let n = |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
    let counted: Vec<&Done> = done.iter().filter(|d| !d.plain_only).collect();
    let files = counted.iter().filter(|d| d.file).count();
    let others = counted.len() - files;
    match (files, others) {
        (0, 0) if o.undo => println!("Nothing to remove."),
        (0, 0) => println!("Nothing to change; everything is already set up."),
        (f, 0) => println!("Done: {} changed.", n(f, "file", "files")),
        (0, x) => println!("Done: {} made.", n(x, "change", "changes")),
        (f, x) => println!(
            "Done: {} changed, and {}.",
            n(f, "file", "files"),
            n(x, "other change", "other changes")
        ),
    }
    if o.undo {
        println!();
        println!("Kept: the brain, its key and the model (onboard --undo never removes them).");
        println!(
            "To delete the brain (its memories go with it), remove {}.",
            rel(ctx, &ctx.brain)
        );
        if ctx.bound_in_registry {
            println!(
                "Kept workspace binding in ~/.mnemo/workspaces.json (run mnemo workspaces unbind to remove it)."
            );
        }
        #[cfg(feature = "embed-candle")]
        if let Ok(d) = mnemo_engine::builtin::cache_dir() {
            println!("To delete the model, remove {}.", tilde(ctx, &d));
        }
        if let Some(line) = keychain_delete_line(&ctx.brain) {
            // A command on a line of its own, never wrapped.
            println!("To delete this brain's keychain entry:");
            println!("    {line}");
        }
        return;
    }
    let mut steps: Vec<String> = Vec::new();
    if let Some(step) = restart_step(restart) {
        steps.push(step);
    }
    if t3code_wired {
        steps.push(T3CODE_HOT_RELOAD_STEP.into());
    }
    steps.extend(person_steps(o, human, clients).iter().map(|s| sentence(s)));
    steps.extend(trust_step(ctx, clients));
    if let Some(proof) = bootstrap_proof_line(bootstrap_out) {
        steps.push(proof);
    } else if brain_created {
        steps.push(first_value_hint(ctx));
    }
    let pen = crate::term::Pen::new(
        crate::term::ColorTier::Plain,
        crate::term::detect_width(None),
        false,
    );
    if !steps.is_empty() {
        println!();
        println!("Next:");
        for (i, s) in steps.iter().enumerate() {
            let lead = format!("  {}. ", i + 1);
            let w = lead.len();
            println!("{}", pen.line(&lead, w, s));
        }
    }
    println!();
    // TTY-BACKTICKS: plain text on a terminal, no Markdown.
    println!("The guide for agents: mnemo onboard --guide");
}

/// A step as a sentence: a capital first, a full stop last.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let mut out: String = match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => return String::new(),
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// The file a symbolic link at `path` leads to (RB-011.5 item 3), or `None`
/// when it isn't a link (or leads nowhere, and is then replaced).
fn through_link(path: &Path) -> Option<PathBuf> {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_symlink())?;
    std::fs::canonicalize(path).ok().map(project::plain)
}

fn shell_words(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.contains(' ') || a.contains('{') || a.contains('"') {
                format!("'{a}'")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One thing done: the line an agent reads, and whether it was a file (a
/// person's "Done: N files changed").
struct Done {
    plain: String,
    file: bool,
    /// Only an agent's line, not counted for a person.
    plain_only: bool,
}

impl Done {
    fn file(plain: String) -> Done {
        Done {
            plain,
            file: true,
            plain_only: false,
        }
    }
    fn other(plain: String) -> Done {
        Done {
            plain,
            file: false,
            plain_only: false,
        }
    }
}

/// What became of one plan item.
enum Outcome {
    Done,
    Failed(String),
    NotRun,
}

/// Do the plan. Returns what was done, each item's outcome, and the error
/// that stopped it (the items after it aren't run). The human steps go in
/// `human`.
fn apply(
    ctx: &Ctx,
    items: &[Item],
    human: &mut Vec<String>,
) -> (
    Vec<Done>,
    Vec<Outcome>,
    Option<super::import_cmd::BootstrapOutcome>,
    Option<String>,
) {
    let mut done = Vec::new();
    let mut outcomes = Vec::new();
    let mut bootstrap_out = None;
    for (i, it) in items.iter().enumerate() {
        match apply_one(ctx, it, human, &mut done, &mut bootstrap_out) {
            Ok(o) => outcomes.push(o),
            Err(e) => {
                outcomes.push(Outcome::Failed(e.clone()));
                outcomes.extend((i + 1..items.len()).map(|_| Outcome::NotRun));
                return (done, outcomes, bootstrap_out, Some(e));
            }
        }
    }
    (done, outcomes, bootstrap_out, None)
}

fn apply_one(
    ctx: &Ctx,
    it: &Item,
    human: &mut Vec<String>,
    done: &mut Vec<Done>,
    bootstrap_out: &mut Option<super::import_cmd::BootstrapOutcome>,
) -> Result<Outcome, String> {
    match it {
        Item::CreateBrain => {
            // A person's view says it (its `[ ADDED ]` line).
            let say = (!crate::term::onboard_is_tty()).then(|| ctx.brain.display().to_string());
            create_brain(&ctx.brain, say.as_deref(), human)?;
            done.push(Done::file(format!("created: {}", ctx.brain.display())));
        }
        Item::BindWorkspace { cloud_notice } => {
            let (ws_canon, brain_canon) = mnemo_engine::workspaces::bind(&ctx.root, &ctx.brain)?;
            if let Some(notice) = cloud_notice {
                done.push(Done::other(notice.clone()));
            }
            done.push(Done::other(format!(
                "bound workspace: {} -> {} (~/.mnemo/workspaces.json)",
                ws_canon.display(),
                brain_canon.display()
            )));
        }
        Item::CreatePersonalBrain(p, is_default) => {
            let say = (!crate::term::onboard_is_tty()).then(|| p.display().to_string());
            create_personal_brain(p, *is_default, say.as_deref(), human)?;
            done.push(Done::file(format!("created personal: {}", p.display())));
        }
        Item::InstallModel(_) => return Ok(install_model(human, done)),
        Item::Bootstrap(_) => return Ok(apply_bootstrap(ctx, done, bootstrap_out)),
        Item::Write { path, old, new, .. } => {
            if old.as_deref() == Some(new.as_str()) {
                return Ok(Outcome::Done);
            }
            // Through a symbolic link to its file, so the link stays.
            let target = through_link(path).unwrap_or_else(|| path.clone());
            mi::write_atomically(&target, new)?;
            done.push(Done::file(format!("wrote: {}", target.display())));
        }
        Item::Remove { path } => {
            std::fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            // The directories it was in, up to the root, when they're
            // left empty (`remove_dir` refuses a directory that isn't).
            let mut dir = path.parent();
            while let Some(d) = dir {
                if d == ctx.root || !d.starts_with(&ctx.root) || std::fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
            done.push(Done::file(format!("removed: {}", path.display())));
        }
        Item::Claude { args, what, tty } => {
            let claude = mi::on_path("claude").ok_or("`claude` isn't on the PATH")?;
            let out = std::process::Command::new(claude)
                .args(args)
                .current_dir(&ctx.root)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("running claude: {e}"))?;
            if !out.status.success() {
                let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
                human.push(format!(
                    "Claude Code: `claude {}` failed ({why}); run it in your own terminal",
                    shell_words(args)
                ));
                return Ok(Outcome::Failed("`claude` failed; see Next".into()));
            }
            // The first half of a replacement isn't a change of its own to
            // a person (it has no line).
            let mut d = Done::other(format!("Claude Code: {what}"));
            d.plain_only = tty.is_none();
            done.push(d);
        }
        Item::BrainOk(_) | Item::Note(_) | Item::Failed(_) | Item::Skip(_) | Item::Ok { .. } => {}
    }
    Ok(Outcome::Done)
}

fn install_model(human: &mut Vec<String>, done: &mut Vec<Done>) -> Outcome {
    #[cfg(feature = "embed-candle")]
    {
        match mnemo_engine::builtin::install(&mut |m| eprintln!("{m}")) {
            Ok(_) => {
                done.push(Done::other("model: installed".into()));
                Outcome::Done
            }
            Err(e) => {
                human.push(format!(
                    "the model couldn't be downloaded ({e}): recall is keyword-only and the hooks \
                     save nothing until `mnemo embedder install` works"
                ));
                Outcome::Failed("couldn't be downloaded; see Next".into())
            }
        }
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        let _ = (human, done);
        Outcome::Done
    }
}

fn dev_bootstrap_embedder() -> Option<(String, String)> {
    #[cfg(feature = "dev-hooks")]
    if let Some(cmd) = std::env::var_os("MNEMO_DEV_HOOK_EMBED_CMD").filter(|v| !v.is_empty()) {
        let name = std::env::var("MNEMO_DEV_HOOK_EMBED_NAME").unwrap_or_else(|_| "dev-hook".into());
        return Some((cmd.to_string_lossy().into_owned(), name));
    }
    None
}

fn bootstrap_embedder_planned(no_model: bool) -> bool {
    if no_model {
        return false;
    }
    if dev_bootstrap_embedder().is_some() {
        return true;
    }
    #[cfg(feature = "embed-candle")]
    {
        true
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        false
    }
}

fn bootstrap_preview_summary(preview: &super::import_cmd::BootstrapPreview) -> String {
    let c = &preview.counts;
    let mut parts = Vec::new();
    if c.git_reverts > 0 {
        parts.push(format!(
            "{} revert{}",
            c.git_reverts,
            if c.git_reverts == 1 { "" } else { "s" }
        ));
    }
    if c.git_decisions > 0 {
        parts.push(format!(
            "{} rationale commit{}",
            c.git_decisions,
            if c.git_decisions == 1 { "" } else { "s" }
        ));
    }
    if c.adr_notes > 0 {
        parts.push(format!(
            "{} ADR note{}",
            c.adr_notes,
            if c.adr_notes == 1 { "" } else { "s" }
        ));
    }
    if c.claude_notes > 0 {
        parts.push(format!(
            "{} Claude note{}",
            c.claude_notes,
            if c.claude_notes == 1 { "" } else { "s" }
        ));
    }
    let breakdown = if parts.is_empty() {
        "0 items".to_string()
    } else {
        parts.join(", ")
    };
    let mut line = format!(
        "stage {} item(s) as [Hypothesis] ({breakdown}; redacted)",
        c.total()
    );
    if let Some(shallow) = &preview.shallow_note {
        line.push_str(&format!(" [{shallow}]"));
    }
    line
}

fn plan_bootstrap(
    ctx: &Ctx,
    o: &Opts,
    brain_exists: bool,
    sections: &mut Vec<(Section, usize)>,
    items: &mut Vec<Item>,
) {
    if o.undo {
        return;
    }
    let want = match o.bootstrap {
        Some(true) => true,
        Some(false) => false,
        None => !brain_exists,
    };
    if !want {
        if o.bootstrap == Some(false) && !brain_exists {
            sections.push((Section::Bootstrap, items.len()));
            items.push(Item::Skip("bootstrap: skipped (--no-bootstrap)".into()));
        }
        return;
    }

    let preview = super::import_cmd::preview_absorb_for_onboard(
        &ctx.root,
        ctx.common.as_deref(),
        &ctx.home,
        brain_exists.then_some(ctx.brain.as_path()),
    );

    if preview.counts.total() == 0 {
        if o.bootstrap == Some(true) {
            sections.push((Section::Bootstrap, items.len()));
            items.push(Item::Ok {
                line: "bootstrap: nothing to absorb (0 reverts, 0 rationale commits, 0 ADRs, 0 Claude notes)".into(),
                what: "nothing to absorb".into(),
            });
        }
        return;
    }

    sections.push((Section::Bootstrap, items.len()));
    if !bootstrap_embedder_planned(o.no_model) {
        let msg = if o.no_model {
            "bootstrap: skipped (--no-model; run mnemo absorb after installing the model)"
        } else {
            "bootstrap: skipped (embedder unavailable; run mnemo absorb with --embed-cmd)"
        };
        items.push(Item::Skip(msg.into()));
        return;
    }

    items.push(Item::Bootstrap(preview));
}

fn apply_bootstrap(
    ctx: &Ctx,
    done: &mut Vec<Done>,
    bootstrap_out: &mut Option<super::import_cmd::BootstrapOutcome>,
) -> Outcome {
    let dev = dev_bootstrap_embedder();
    let runtime_ready = dev.is_some() || {
        #[cfg(feature = "embed-candle")]
        {
            super::builtin_ready()
        }
        #[cfg(not(feature = "embed-candle"))]
        {
            false
        }
    };
    if !runtime_ready {
        done.push(Done::other(
            "bootstrap: skipped (embedder unavailable; run mnemo absorb later)".into(),
        ));
        return Outcome::Done;
    }

    let (cmd, name) = match dev.as_ref() {
        Some((c, n)) => (Some(c.as_str()), Some(n.as_str())),
        None => (None, None),
    };
    match super::import_cmd::run_absorb_for_onboard(
        &ctx.brain,
        &ctx.root,
        ctx.common.as_deref(),
        &ctx.home,
        cmd,
        name,
    ) {
        Ok(outcome) => {
            let staged = outcome.added + outcome.updated + outcome.unchanged;
            done.push(Done::other(format!(
                "bootstrap: staged {staged} item(s) as [Hypothesis] ({} added, {} updated, {} unchanged, {} redacted)",
                outcome.added, outcome.updated, outcome.unchanged, outcome.redacted_secrets
            )));
            *bootstrap_out = Some(outcome);
            Outcome::Done
        }
        Err(e) => Outcome::Failed(format!("bootstrap skipped ({e})")),
    }
}

fn bootstrap_proof_line(out: Option<&super::import_cmd::BootstrapOutcome>) -> Option<String> {
    let o = out?;
    let staged = o.added + o.updated + o.unchanged;
    if staged == 0 {
        return None;
    }
    if let Some((file, key)) = &o.try_it_now {
        return Some(super::import_cmd::format_try_it_now(file, key));
    }
    Some(format!(
        "Try it now: mnemo inspect  (staged {staged} item(s) as [Hypothesis] -- confirm keepers \
         with mnemo confirm <key>)"
    ))
}

fn create_personal_brain(
    brain: &Path,
    is_default: bool,
    say: Option<&str>,
    human: &mut Vec<String>,
) -> Result<(), String> {
    if is_default {
        project::refuse_link(brain)?;
    }
    if brain.is_file() {
        return Ok(());
    }
    project::create_personal_dir(brain, is_default)?;
    match create_brain(brain, say, human) {
        Ok(()) => Ok(()),
        Err(e) => {
            if let Ok(pp) = std::env::var("MNEMO_PASSPHRASE") {
                if !pp.is_empty() {
                    let cfg = mnemo_engine::MnemoConfig {
                        dimensions: 384,
                        ..Default::default()
                    };
                    let mut db = mnemo_engine::Mnemo::create(brain, &pp, cfg)
                        .map_err(|err| err.to_string())?;
                    db.remember(mnemo_engine::Memory::scaffold_manifest(384))
                        .map_err(|err| err.to_string())?;
                    db.flush().map_err(|err| err.to_string())?;
                    db.close().map_err(|err| err.to_string())?;
                    if let Some(shown) = say {
                        println!(
                            "created personal brain {shown} (encrypted with MNEMO_PASSPHRASE)"
                        );
                    }
                    return Ok(());
                }
            }
            Err(e)
        }
    }
}

/// Run `mnemo onboard` (without `--guide`).
pub fn run(o: Opts) -> Result<(), String> {
    if o.scope == Scope::Project && (o.with_personal || o.personal_rw || !o.attach.is_empty()) {
        return Err(
            "`mnemo onboard --with-personal` / `--personal-rw` / `--attach` cannot be used with \
             `--scope project` because attached brain paths are machine-local and must never leak \
             into committed repository configs; use `--scope local` (the default) or set \
             `MNEMO_ATTACH` in your environment"
                .into(),
        );
    }
    let mut ctx = context(&o)?;
    let clients = clients(&o, &ctx);
    let (attaches, personal_to_create) = resolve_onboard_attaches(&ctx, &clients, &o)?;
    ctx.attaches = attaches;
    let mut items = Vec::new();
    if !o.undo {
        project::refuse_link(&ctx.brain)?;
    }
    let exists = ctx.brain.is_file();
    // Where each group starts, for a person's view.
    let mut sections = vec![(Section::Brain, 0)];
    if !o.undo {
        if exists {
            let from = check_brain(&ctx.brain)?;
            items.push(Item::BrainOk(from));
        } else {
            items.push(Item::CreateBrain);
        }
        if let Some(ref bp) = ctx.bind {
            if bp.already_bound {
                items.push(Item::Ok {
                    line: format!(
                        "workspace binding: {} -> {} (already bound)",
                        ctx.root.display(),
                        ctx.brain.display()
                    ),
                    what: format!(
                        "bound in ~/.mnemo/workspaces.json ({})",
                        tilde(&ctx, &ctx.brain)
                    ),
                });
            } else {
                items.push(Item::BindWorkspace {
                    cloud_notice: bp.cloud_notice.clone(),
                });
            }
        }
        if let Some((p, is_default)) = personal_to_create {
            items.push(Item::CreatePersonalBrain(p, is_default));
        }
    }
    sections.push((Section::Model, items.len()));
    plan_model(o.no_model, o.undo, &mut items);
    plan_bootstrap(&ctx, &o, exists, &mut sections, &mut items);
    if clients.is_empty() {
        sections.push((Section::Other, items.len()));
        items.push(Item::Skip(
            "no client found (Claude Code, Cursor, Antigravity, Codex, VS Code, Devin, Gemini CLI \
             or T3 Code): nothing to wire. Pass --client \
             claude-code,cursor,antigravity,codex,vscode,devin,gemini-cli,t3code to wire one anyway"
                .into(),
        ));
    }
    for c in &clients {
        match c {
            Target::ClaudeCode => {
                sections.push((Section::ClaudeCode, items.len()));
                plan_claude(&ctx, o.undo, &mut items)
            }
            Target::Cursor => {
                sections.push((Section::Cursor, items.len()));
                plan_cursor(&ctx, o.undo, &mut items)
            }
            Target::Antigravity => {
                sections.push((Section::Antigravity, items.len()));
                plan_antigravity(&ctx, o.undo, &mut items)
            }
            Target::Codex => {
                sections.push((Section::Codex, items.len()));
                plan_codex(&ctx, o.undo, &mut items)
            }
            Target::Vscode => {
                sections.push((Section::Vscode, items.len()));
                plan_vscode(&ctx, o.undo, &mut items)
            }
            Target::Devin => {
                sections.push((Section::Devin, items.len()));
                plan_devin(&ctx, o.undo, &mut items)
            }
            Target::GeminiCli => {
                sections.push((Section::GeminiCli, items.len()));
                plan_gemini_cli(&ctx, o.undo, &mut items)
            }
            Target::T3Code => {
                sections.push((Section::T3Code, items.len()));
                plan_t3code(&ctx, o.undo, &mut items)
            }
        }
    }
    // RB-025.4: never mutate an already git-tracked repo file with
    // machine-local `--attach` paths (e.g. `.cursor/mcp.json`, `.vscode/mcp.json`,
    // `.codex/config.toml`, `.gemini/settings.json`, `.mcp.json` tracked from
    // an earlier `--scope project` run or shared team config).
    if !o.undo && !ctx.attaches.is_empty() && ctx.common.is_some() {
        for it in &mut items {
            let skip_msg = match it {
                Item::Write { path, new, .. }
                    if path.starts_with(&ctx.root)
                        && !ctx.common.as_deref().is_some_and(|c| path.starts_with(c))
                        && project::tracked(&ctx.root, path)
                        && new.contains("--attach") =>
                {
                    let label = rel(&ctx, path);
                    Some(format!(
                        "{label} is git-tracked: refusing to write machine-local --attach paths \
                         into a committed file (set MNEMO_ATTACH in your environment or use a \
                         local-only config such as Claude Code local scope or \
                         .devin/mcp_config.local.json)"
                    ))
                }
                _ => None,
            };
            if let Some(msg) = skip_msg {
                *it = Item::Skip(msg);
            }
        }
    }
    if ctx.common.is_some() {
        sections.push((Section::Git, items.len()));
        plan_exclude(&ctx, o.undo, &mut items);
    }
    let person = crate::term::onboard_is_tty();
    let changes = items.iter().filter(|i| i.is_change()).count();
    if person {
        let pen = crate::term::Pen::for_stdout(true, None);
        let view = View {
            ctx: &ctx,
            items: &items,
            sections: &sections,
            clients: &clients,
            pen: &pen,
        };
        return run_person(&view, &o, changes);
    }
    show(&ctx, &items, o.undo);
    if o.print {
        return Ok(());
    }
    let mut human = Vec::new();
    let (done, outcomes, bootstrap_out) = if changes == 0 {
        println!(
            "{}",
            if o.undo {
                "nothing to remove"
            } else {
                "already set up"
            }
        );
        (Vec::new(), Vec::new(), None)
    } else {
        if !o.yes {
            if !interactive() {
                println!(
                    "nothing was written; run `mnemo onboard{} --yes` to write it",
                    if o.undo { " --undo" } else { "" }
                );
                std::process::exit(3);
            }
            if !mi::confirm(&question(&o, changes))? {
                return Err("nothing was written".into());
            }
        }
        match apply(&ctx, &items, &mut human) {
            (_, _, _, Some(e)) => return Err(e),
            (done, outcomes, bootstrap_out, None) => (done, outcomes, bootstrap_out),
        }
    };
    let restart = changed_clients(&sections, &items, &outcomes);
    let t3code_wired = section_changed(&sections, &items, &outcomes, Section::T3Code);
    let brain_created = created_project_brain(&items, &outcomes);
    // The guide first, then the summary, so the output ends with the human
    // steps: an agent that reads only the tail still sees them (v0.16.1).
    if !o.undo {
        print!("{}", mnemo_engine::guide::markdown());
    }
    let done: Vec<String> = done.into_iter().map(|d| d.plain).collect();
    let steps = summary(
        &ctx,
        &o,
        &done,
        &human,
        &restart,
        t3code_wired,
        &clients,
        brain_created,
        bootstrap_out.as_ref(),
    );
    if steps > 0 && !interactive() {
        println!(
            "mnemo: the human steps above are for the person you work for: pass them on word for \
             word"
        );
    }
    Ok(())
}

/// `Write these N changes?` (`Make` for `--undo`).
fn question(o: &Opts, changes: usize) -> String {
    format!(
        "{} these {changes} change{}?",
        if o.undo { "Make" } else { "Write" },
        if changes == 1 { "" } else { "s" }
    )
}

/// What a person's run draws from.
struct View<'a> {
    ctx: &'a Ctx,
    items: &'a [Item],
    sections: &'a [(Section, usize)],
    clients: &'a [Target],
    pen: &'a crate::term::Pen,
}

/// ONBOARD-UX: a person's run. Tags report what's true or done, so they
/// come straight away with `--yes` or with nothing to change; otherwise the
/// plan comes first in the future tense, then the question, then the tags.
fn run_person(v: &View, o: &Opts, changes: usize) -> Result<(), String> {
    let ctx = v.ctx;
    let brain_name = crate::term::brain_label(&ctx.brain.display().to_string());
    let scope_line = format!("{} scope", ctx.scope.word());
    for line in v
        .pen
        .compact_header(Some("onboard"), &brain_name, &scope_line, None)
    {
        println!("{line}");
    }
    println!();
    println!(
        "mnemo onboard{}: {} ({} scope)",
        if o.undo { " --undo" } else { "" },
        tilde(ctx, &ctx.root),
        ctx.scope.word()
    );
    println!();
    if changes == 0 {
        show_tags(&view_lines(ctx, v.items, v.sections, None), v.pen);
        println!();
        summary_tty(ctx, o, &[], &[], &[], false, v.clients, false, None);
        return Ok(());
    }
    if o.print || !o.yes {
        show_plan(&view_lines(ctx, v.items, v.sections, None), v.pen);
        println!();
        if o.print || !interactive() {
            println!(
                "Nothing was written; run mnemo onboard{} --yes to write it.",
                if o.undo { " --undo" } else { "" }
            );
            if o.print {
                return Ok(());
            }
            std::process::exit(3);
        }
        if !mi::confirm(&question(o, changes))? {
            return Err("nothing was written".into());
        }
        println!();
    }
    let mut human = Vec::new();
    let (done, mut outcomes, bootstrap_out, err) = apply(ctx, v.items, &mut human);
    // A reason names a path from the repository, as every line does.
    let root = format!("{}{}", ctx.root.display(), std::path::MAIN_SEPARATOR);
    for oc in &mut outcomes {
        if let Outcome::Failed(why) = oc {
            *why = why.replace(&root, "");
        }
    }
    show_tags(
        &view_lines(ctx, v.items, v.sections, Some(&outcomes)),
        v.pen,
    );
    println!();
    // Restart only the clients whose files were written.
    let restart = changed_clients(v.sections, v.items, &outcomes);
    let t3code_wired = section_changed(v.sections, v.items, &outcomes, Section::T3Code);
    let brain_created = created_project_brain(v.items, &outcomes);
    summary_tty(
        ctx,
        o,
        &done,
        &human,
        &restart,
        t3code_wired,
        v.clients,
        brain_created,
        bootstrap_out.as_ref(),
    );
    match err {
        // The [FAILED ] line above names it.
        Some(_) => Err("a change failed, and the ones after it weren't made".into()),
        None => Ok(()),
    }
}

/// Clients whose config files actually changed in this run (shared by TTY and
/// non-TTY summaries so human and agent runs emit identical restart guidance).
fn changed_clients(
    sections: &[(Section, usize)],
    items: &[Item],
    outcomes: &[Outcome],
) -> Vec<&'static str> {
    sections
        .iter()
        .enumerate()
        .filter(|(i, (sec, start))| {
            let end = sections.get(i + 1).map_or(items.len(), |(_, e)| *e);
            matches!(
                sec,
                Section::ClaudeCode
                    | Section::Cursor
                    | Section::Antigravity
                    | Section::Codex
                    | Section::Vscode
                    | Section::Devin
                    | Section::GeminiCli
            ) && (*start..end)
                .any(|k| items[k].is_change() && matches!(outcomes.get(k), Some(Outcome::Done)))
        })
        .map(|(_, (sec, _))| sec.title())
        .collect()
}

/// Guidance emitted when T3 Code's `settings.json` was written (plain text,
/// zero Markdown backticks per TTY-BACKTICKS).
const T3CODE_HOT_RELOAD_STEP: &str = "T3 Code hot-reloads settings.json on save; start a new \
    thread (or check Settings -> Tools) to use mnemo across worktrees.";

/// True iff `target` section had at least one completed change in this run.
fn section_changed(
    sections: &[(Section, usize)],
    items: &[Item],
    outcomes: &[Outcome],
    target: Section,
) -> bool {
    sections.iter().enumerate().any(|(i, (sec, start))| {
        if *sec != target {
            return false;
        }
        let end = sections.get(i + 1).map_or(items.len(), |(_, e)| *e);
        (*start..end)
            .any(|k| items[k].is_change() && matches!(outcomes.get(k), Some(Outcome::Done)))
    })
}

fn restart_step(restart: &[&str]) -> Option<String> {
    if restart.is_empty() {
        return None;
    }
    Some(format!(
        "Restart {} (or start a new session) so {} the changes.",
        and_list(&restart.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
        if restart.len() == 1 {
            "it loads"
        } else {
            "they load"
        }
    ))
}

/// True iff this onboard run newly created the project brain (false on bare
/// re-runs over an existing brain or `--undo`).
fn created_project_brain(items: &[Item], outcomes: &[Outcome]) -> bool {
    items
        .iter()
        .zip(outcomes.iter())
        .any(|(it, oc)| matches!(it, Item::CreateBrain) && matches!(oc, Outcome::Done))
}

/// Passive, zero-mutation first-60s value hint emitted ONLY when a project
/// brain is newly created (`v0.29.1`, identical in TTY and non-TTY output,
/// plain text with no Markdown backticks per TTY-BACKTICKS).
fn first_value_hint(ctx: &Ctx) -> String {
    let claude_notes = super::import_cmd::count_claude_memory_notes(&ctx.home, &ctx.root);
    if claude_notes > 0 {
        return format!(
            "Found {claude_notes} Claude memory note(s) — preview import: mnemo import --from \
             claude-memory --dry-run (then re-run without --dry-run to import)."
        );
    }
    let existing_docs = ctx.root.join("CLAUDE.md").is_file()
        || ctx.root.join("AGENTS.md").is_file()
        || ctx.root.join("README.md").is_file()
        || ctx.root.join("readme.md").is_file()
        || ctx.root.join("docs").is_dir();
    if existing_docs {
        "Existing repo detected — preview Markdown import with mnemo import --from markdown \
         <path> --dry-run, or seed 3-5 confirmed decisions (mnemo remember --key \
         decision.<topic> --confirm --text \"...\") and project intent (mnemo essence add \
         --project --section intent --text \"...\")."
            .into()
    } else {
        "New project — add your first project intent (mnemo essence add --project --section \
         intent --text \"...\") and stack decision (mnemo remember --key decision.stack \
         --confirm --text \"...\") so Session 1 recall is immediately useful."
            .into()
    }
}

/// The summary, with the human steps last. Returns how many there were.
#[allow(clippy::too_many_arguments)]
fn summary(
    ctx: &Ctx,
    o: &Opts,
    done: &[String],
    human: &[String],
    restart: &[&str],
    t3code_wired: bool,
    clients: &[Target],
    brain_created: bool,
    bootstrap_out: Option<&super::import_cmd::BootstrapOutcome>,
) -> usize {
    println!();
    for d in done {
        println!("{d}");
    }
    println!("brain: {}", ctx.brain.display());
    if o.undo {
        println!("kept: the brain, its key and the model; onboard --undo never removes them");
        println!(
            "to delete the brain (its memories go with it): remove {}",
            ctx.brain.display()
        );
        if ctx.bound_in_registry {
            println!(
                "kept: workspace binding in ~/.mnemo/workspaces.json (run `mnemo workspaces \
                 unbind` to remove it)"
            );
        }
        #[cfg(feature = "embed-candle")]
        if let Ok(d) = mnemo_engine::builtin::cache_dir() {
            println!("to delete the model: remove {}", d.display());
        }
    }
    let steps = human_steps(ctx, o, human, restart, t3code_wired, clients);
    if let Some(line) = keychain_delete_line(&ctx.brain) {
        println!("to delete this brain's keychain entry: {line}");
    }
    if !o.undo {
        if let Some(proof) = bootstrap_proof_line(bootstrap_out) {
            println!("{proof}");
        } else if brain_created {
            println!("next step: {}", first_value_hint(ctx));
        }
    }
    for s in &steps {
        println!("human step: {s}");
    }
    steps.len()
}

/// The steps only the person can do: restart wired editors, recovery/client
/// steps, and scoped workspace-trust prompt last (matching TTY `summary_tty`).
fn human_steps(
    ctx: &Ctx,
    o: &Opts,
    human: &[String],
    restart: &[&str],
    t3code_wired: bool,
    clients: &[Target],
) -> Vec<String> {
    let mut steps = Vec::new();
    if !o.undo {
        if let Some(step) = restart_step(restart) {
            steps.push(step);
        }
        if t3code_wired {
            steps.push(T3CODE_HOT_RELOAD_STEP.into());
        }
    }
    steps.extend(person_steps(o, human, clients));
    if !o.undo {
        if let Some(trust) = trust_step(ctx, clients) {
            steps.push(trust);
        }
    }
    steps
}

/// The person's steps but the trust prompt.
fn person_steps(o: &Opts, human: &[String], clients: &[Target]) -> Vec<String> {
    let mut steps: Vec<String> = human.to_vec();
    if !o.undo {
        if clients.contains(&Target::Codex) {
            steps.push(
                "In Codex, run /hooks once to trust emnemo hooks (and approve project trust if \
                 prompted)"
                    .into(),
            );
        }
        if o.no_model {
            steps.push(
                "the hooks save transcripts only once the model is installed: run `mnemo \
                 embedder install`"
                    .into(),
            );
        }
        if o.plugin {
            steps.push(
                "if the plugin install was refused (Claude Code ignores -y when an agent runs it), \
                 run `claude plugin install mnemo --marketplace toarchkumar/mnemo` in your own \
                 terminal"
                    .into(),
            );
        }
    }
    steps
}

/// ONBOARD-UX: the trust step for the clients wired here, only where it may
/// be needed. Claude Code's half goes when its record says the folder is
/// trusted; Cursor keeps no such record we know of.
fn trust_step(ctx: &Ctx, clients: &[Target]) -> Option<String> {
    let mut who = Vec::new();
    if clients.contains(&Target::ClaudeCode) && claude_trusted(ctx) != Some(true) {
        who.push("Claude Code");
    }
    if clients.contains(&Target::Cursor) {
        who.push("Cursor");
    }
    match who.as_slice() {
        [] => None,
        [one] => Some(format!(
            "If {one} asks you to trust this folder, accept: it runs the hooks only in a \
             trusted folder."
        )),
        _ => Some(
            "If Claude Code or Cursor asks you to trust this folder, accept: they run the hooks \
             only in a trusted folder."
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_allow_rules_and_no_others() {
        for ours in [
            "mcp__mnemo__*",
            "Bash(mnemo wait *)",
            "Bash(~/.local/bin/mnemo inbox *)",
            "Bash(/opt/x/mnemo ack *)",
            "Bash(\"/a b/mnemo\" wait *)",
            "Bash(C:\\tools\\mnemo.exe wait *)",
        ] {
            assert!(is_our_rule(ours), "{ours}");
        }
        for theirs in [
            "mcp__mnemo__recall",
            "mcp__other__*",
            "Bash(mnemo post *)",
            "Bash(mnemo wait)",
            "Bash(mnemo wait --as worker-a)",
            "Bash(mnemo *)",
            "Bash(notmnemo wait *)",
            "Bash(npm run *)",
            "Read(./mnemo wait *)",
        ] {
            assert!(!is_our_rule(theirs), "{theirs}");
        }
    }

    #[test]
    fn our_agy_allow_rules_and_no_others() {
        for ours in [
            "mcp(mnemo/*)",
            "mcp(mnemo_mnemo/*)",
            "command(mnemo wait)",
            "command(~/.local/bin/mnemo inbox)",
            "command(/opt/x/mnemo ack)",
            "command(\"/a b/mnemo\" wait)",
            "command(C:\\tools\\mnemo.exe wait)",
        ] {
            assert!(is_our_agy_rule(ours), "{ours}");
        }
        for theirs in [
            "mcp(other/*)",
            "mcp(mnemo/recall)",
            "command(mnemo post)",
            "command(mnemo wait --as worker-a)",
            "command(mnemo)",
            "command(notmnemo wait)",
            "command(git status)",
            "Bash(mnemo wait *)",
        ] {
            assert!(!is_our_agy_rule(theirs), "{theirs}");
        }
    }

    #[test]
    fn our_hooks_and_servers_are_recognised_in_both_forms() {
        for c in [
            "mnemo hook session-start --client claude-code",
            "/usr/local/bin/mnemo hook session-end --client cursor",
            "\"/Users/me/My Apps/mnemo\" hook pre-compact --client claude-code",
            "\"/Users/me/My Apps/mnemo\" -C \"/Users/me/My Repo\" hook session-start --client antigravity",
            "mnemo -C /tmp/repo hook stop --client antigravity",
            "C:\\tools\\mnemo.exe hook session-start --client claude-code",
        ] {
            assert!(is_our_hook(c), "{c}");
        }
        for c in [
            "mnemo serve --mcp",
            "./my-script.sh hook",
            "notmnemo hook x",
            "echo mnemo hook",
            "mnemo-other hook session-start",
        ] {
            assert!(!is_our_hook(c), "{c}");
        }
        assert!(is_our_server(
            &json!({"command": "/x/mnemo", "args": ["serve", "--mcp"]})
        ));
        assert!(is_our_server(
            &json!({"command": "mnemo", "args": ["-C", "${workspaceFolder}", "serve"]})
        ));
        assert!(!is_our_server(
            &json!({"command": "npx", "args": ["mnemo", "serve"]})
        ));
        assert!(!is_our_server(
            &json!({"command": "mnemo", "args": ["about"]})
        ));
    }

    #[test]
    fn hooks_merge_beside_a_users_own_and_undo_leaves_them() {
        let user =
            json!({"SessionStart": [{"hooks": [{"type": "command", "command": "./mine.sh"}]}]});
        let ours = vec![(
            "SessionStart".to_string(),
            "mnemo hook session-start --client claude-code".to_string(),
            15,
        )];
        let added = claude_hooks(Some(user.clone()), &ours);
        assert_eq!(added["SessionStart"].as_array().unwrap().len(), 2);
        // Adding again replaces ours, never doubles it.
        let again = claude_hooks(Some(added.clone()), &ours);
        assert_eq!(again, added);
        // Undo leaves the user's.
        assert_eq!(claude_hooks(Some(added), &[]), user);
        // Cursor's flat arrays.
        let cu = json!({"sessionStart": [{"command": "./mine.sh"}]});
        let ours = vec![(
            "sessionStart".to_string(),
            "mnemo hook session-start --client cursor".to_string(),
            15,
        )];
        let added = cursor_hooks(Some(cu.clone()), &ours);
        assert_eq!(added["sessionStart"].as_array().unwrap().len(), 2);
        assert_eq!(cursor_hooks(Some(added), &[]), cu);
        // Antigravity's flat arrays under top-level `"mnemo"` key.
        let agy = json!({"SessionStart": [{"type": "command", "command": "./mine.sh"}]});
        let ours = vec![(
            "SessionStart".to_string(),
            "\"/bin/mnemo\" -C \"/tmp/repo\" hook session-start --client antigravity".to_string(),
            15,
        )];
        let added = antigravity_hooks(Some(agy.clone()), &ours);
        let arr = added["SessionStart"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[1]["type"], "command");
        assert!(arr[1].get("matcher").is_none());
        assert!(arr[1].get("hooks").is_none());
        assert_eq!(antigravity_hooks(Some(added.clone()), &ours), added);
        assert_eq!(antigravity_hooks(Some(added), &[]), agy);
    }

    #[test]
    fn set_member_keeps_the_rest_of_the_text() {
        let old = "{\n  \"theme\": \"dark\",\n  \"x\": {\"a\":   1}\n}\n";
        let new = set_member(old, "hooks", Some(&json!({"A": []}))).unwrap();
        assert!(new.contains("{\"a\":   1}"), "{new}");
        assert!(new.find("theme").unwrap() < new.find("hooks").unwrap());
        let back = set_member(&new, "hooks", None).unwrap();
        assert!(
            !back.contains("hooks") && back.contains("{\"a\":   1}"),
            "{back}"
        );
        assert!(set_member("{ not json", "hooks", None).is_err());
    }

    #[test]
    fn t3code_canonical_and_flat_detection_equivalence_and_lossless_undo() {
        let exe = "/usr/local/bin/mnemo";
        let canonical = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": exe,
                "args": ["serve", "--mcp", "--shared"],
                "env": [],
            }
        });
        let flat = json!({
            "command": exe,
            "args": ["serve", "--mcp", "--shared"],
        });
        let flat_with_type = json!({
            "type": "stdio",
            "command": exe,
            "args": ["serve", "--mcp", "--shared"],
        });
        let custom_canonical = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": "npx",
                "args": ["my-custom-mnemo"],
                "env": [],
            }
        });
        let custom_http = json!({
            "enabled": true,
            "transport": {
                "type": "http",
                "url": "https://example.com/mcp",
            }
        });

        // Both canonical and flat mnemo entries are recognised; unrelated custom entries are not.
        assert!(is_our_server(&canonical));
        assert!(is_our_server(&flat));
        assert!(is_our_server(&flat_with_type));
        assert!(!is_our_server(&custom_canonical));
        assert!(!is_our_server(&custom_http));

        // Idempotent match on canonical (with or without empty env) and matching flat entries.
        assert!(same_server(&canonical, &canonical));
        let canonical_no_env = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": exe,
                "args": ["serve", "--mcp", "--shared"],
            }
        });
        assert!(same_server(&canonical_no_env, &canonical));
        assert!(same_server(&flat, &canonical));
        assert!(same_server(&flat_with_type, &canonical));

        // Mismatched command, `-C`, secrets in env, or disabled entry are NOT equivalent.
        let flat_with_c = json!({
            "command": exe,
            "args": ["-C", "/tmp/repo", "serve", "--mcp", "--shared"],
        });
        assert!(!same_server(&flat_with_c, &canonical));
        let canonical_with_secret = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": exe,
                "args": ["serve", "--mcp", "--shared"],
                "env": [{"name": "MNEMO_PASSPHRASE", "value": "hunter2"}],
            }
        });
        assert!(!same_server(&canonical_with_secret, &canonical));
        let disabled = json!({
            "enabled": false,
            "transport": {
                "type": "stdio",
                "command": exe,
                "args": ["serve", "--mcp", "--shared"],
                "env": [],
            }
        });
        assert!(!same_server(&disabled, &canonical));

        // `--attach` extraction works on canonical T3 `transport.args`.
        let with_attach = json!({
            "enabled": true,
            "transport": {
                "type": "stdio",
                "command": exe,
                "args": ["serve", "--mcp", "--shared", "--attach", "personal:/tmp/p.mnemo:ro"],
                "env": [],
            }
        });
        let attaches = extract_attaches_from_entry(&with_attach);
        assert_eq!(attaches.len(), 1);
        assert_eq!(attaches[0].alias, "personal");

        // Lossless undo removes ONLY `mcpServers.mnemo`, preserving `projectSettingsOverrides`
        // and other servers' exact text/order.
        let old = concat!(
            "{\n",
            "  \"theme\": \"dark\",\n",
            "  \"projectSettingsOverrides\": {\"proj_abc\": {\"model\":   \"claude-opus\"}},\n",
            "  \"mcpServers\": {\n",
            "    \"github\": {\"enabled\": true, \"transport\": {\"type\": \"stdio\", \"command\": \"gh-mcp\",   \"args\": []}},\n",
            "    \"mnemo\": {\"enabled\": true, \"transport\": {\"type\": \"stdio\", \"command\": \"/usr/local/bin/mnemo\", \"args\": [\"serve\", \"--mcp\", \"--shared\"], \"env\": []}}\n",
            "  }\n",
            "}\n",
        );
        let undone = without_server_under(old, "mcpServers", "mnemo").unwrap();
        assert!(
            undone.contains("{\"proj_abc\": {\"model\":   \"claude-opus\"}}"),
            "{undone}"
        );
        assert!(
            undone.contains("\"command\": \"gh-mcp\",   \"args\": []"),
            "{undone}"
        );
        assert!(!undone.contains("\"mnemo\""), "{undone}");
        let parsed: Value = serde_json::from_str(&undone).unwrap();
        assert!(parsed["mcpServers"]["github"].is_object());
        assert!(parsed["mcpServers"].get("mnemo").is_none());
    }
}
