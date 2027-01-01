//! `mnemo` — command-line interface to the Mnemo encrypted memory engine.
//!
//! Passphrases are read from `--passphrase` or, if omitted, the
//! `MNEMO_PASSPHRASE` environment variable. Passing secrets on a command line
//! is insecure (they land in shell history and process listings); prefer the
//! environment variable, and for real use prefer the library API.

use std::process::ExitCode;

#[path = "mnemo/auto_stage.rs"]
mod auto_stage;
#[path = "mnemo/export.rs"]
mod export;
#[path = "mnemo/hook.rs"]
mod hook;
#[path = "mnemo/import_cmd.rs"]
mod import_cmd;
#[path = "mnemo/inspect.rs"]
mod inspect;
#[path = "mnemo/mcp_install.rs"]
mod mcp_install;
#[path = "mnemo/onboard.rs"]
mod onboard;
#[path = "mnemo/policy_cmd.rs"]
mod policy_cmd;
#[path = "mnemo/project.rs"]
mod project;
#[path = "mnemo/sync_cmd.rs"]
mod sync_cmd;
#[path = "mnemo/term.rs"]
mod term;
#[path = "mnemo/v0280_cmd.rs"]
mod v0280_cmd;
#[path = "mnemo/wait.rs"]
mod wait;
#[path = "mnemo/watch.rs"]
mod watch;
#[path = "mnemo/workspaces_cmd.rs"]
mod workspaces_cmd;

use clap::{Parser, Subcommand, ValueEnum};
use mnemo_engine::{
    Memory, MemoryType, Metric, Mnemo, MnemoConfig, RecallRequest, RecallResult, Result, Ulid,
};

const HELP_TEMPLATE: &str = "\
{about-with-newline}
{usage-heading} {usage}

Start here (5 everyday commands):
  onboard        Set up project memory and wire your editors
  recall         Search memories by meaning and keywords
  remember       Store a memory or keyed fact
  why            Explain why a file, commit, PR, or decision is the way it is
  inspect        Browse a brain in your local web UI

Knowledge & Provenance:
  about          Print a brain's onboarding summary
  absorb         Bootstrap a brain from local git history, ADRs, and Claude memory
  boot           Build a budgeted cold-start context packet
  brief          Generate a privacy-safe decision brief (for PRs or handoffs)
  commit         Atomically commit a JSON batch of facts, essence, and turns
  confirm        Promote a working fact or hypothesis to a confirmed decision
  consolidate    Prepare a read-only memory consolidation plan
  dedupe         Find and supersede near-duplicate unkeyed facts
  essence        Manage project and thread essence (render, add, update, resolve)
  forget         Tombstone a memory by ULID
  get            Fetch a memory by ULID or live key
  history        Walk the full supersession history of a keyed fact
  link           Link and verify canonical external files
  list           List memories with optional filters
  pinned         List zero-omission pinned invariants
  render         Export live facts as a Markdown table, CSV, or Obsidian wiki mirror
  search         Run an exact nearest-neighbour vector search
  stale          List stale facts, tasks, messages, or linked files
  supersede      Mark an unkeyed memory superseded by a newer one
  thread         Ingest, search, read, export, or forget session transcripts
  unpin          Remove pinned status from a memory
  update         Edit a memory in place

Multi-Agent Coordination:
  ack            Acknowledge an inbox message
  claim          Take, renew, release, or inspect short-lived resource claims
  finding        Add, triage, verify, or list code/design review findings
  inbox          Read unread messages addressed to you, your role, or all
  post           Post a pointer message to an agent, role, or all
  task           Manage shared tasks (add, next, take, update, get, list)
  wait           Block until new work or messages arrive
  wake           Pause, resume, or check the wake-up kill switch
  watch          Live read-only terminal dashboard for agents and tasks

Storage, Sync & Crypto:
  backup         Create and verify a dated encrypted backup
  brain          Move or relocate the current workspace's brain file
  cache          Manage the encrypted exact/semantic result cache
  compact        Rebuild the file, dropping tombstones and upgrading format
  default-agent  Inspect or set the brain's default agent slot
  demo           Run an interactive quickstart demo
  doctor         Run read-only health, curation, and privacy hygiene checks
  embedder       Install or inspect the built-in local embedding model
  export         Export a privacy-filtered Markdown snapshot (docs/brain.md)
  hook           Run editor lifecycle hooks installed by `mnemo onboard`
  import         Import memories from JSONL, git history, Claude memory, or Markdown
  index          Build, rebuild, or drop the IVF+PQ approximate index
  info           Print database statistics
  init           Create a new empty encrypted brain
  mcp            Install or configure MCP server entries for editors
  merge          Merge two diverged copies of a brain
  policy         Manage inside-brain privacy rules and `.mnemoignore`
  recovery-code  Show a brain's recovery code from the key store
  reembed        Re-embed every live memory with a new embedder
  rekey          Re-encrypt the data key under a new passphrase or key
  restore        Restore a brain to an earlier snapshot
  serve          Run the stdio MCP server (`serve --mcp --shared`)
  snapshots      List or diff retained snapshots
  stats          Print concise brain storage and cache statistics
  sync           Push, pull, or check end-to-end encrypted sync status
  unlock         Store a brain's key in the OS keychain from its recovery code
  verify         Decrypt and verify every live record in a brain
  workspaces     List, unbind, or prune local workspace-to-brain bindings
  help           Print this message or the help of the given subcommand(s)

Options:
{options}
";

/// emnemo — encrypted, single-file memory for coding agents.
#[derive(Parser)]
#[command(
    name = "mnemo",
    version,
    about = "emnemo — encrypted, single-file memory for coding agents",
    long_about = None,
    help_template = HELP_TEMPLATE
)]
struct Cli {
    /// How long to wait for the brain's lock when another process holds it
    /// (shared mode): `10s`, `500ms`, `2m`, or a number of seconds. Reads run
    /// alongside other readers, and readers come first. A hook that only reads
    /// should pass `--wait 2s`; one that saves keeps the default, since busy
    /// readers can hold a write longer.
    #[arg(long, global = true, value_name = "DURATION", default_value = "10s",
          value_parser = parse_wait)]
    wait: std::time::Duration,
    /// Load the built-in embedder from this directory (its `config.json`,
    /// `tokenizer.json` and `model.safetensors`) instead of the cache, and
    /// never download. When they're the pinned files it's the built-in
    /// embedder; otherwise the identity records each file's SHA-256.
    #[arg(long, global = true, value_name = "DIR")]
    model_dir: Option<std::path::PathBuf>,
    /// Run as if started in this directory, like git's `-C`. Relative paths
    /// are read from it, and a brain argument left out is this directory's
    /// project brain.
    #[arg(short = 'C', global = true, value_name = "DIR")]
    dir: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Command,
}

/// 12.2 step 1: the brain argument of the commands that may leave it out
/// (an empty string when it was left out), or `None` for the others.
/// `get` takes `[PATH] <ID>` ([`shift_get_args`] moves a lone ID); the
/// other commands with a positional argument after the brain (`update`,
/// `thread start`, `essence update|resolve|remove`) keep it required, and
/// so do the ones that rewrite or replace the file (`compact`, `reembed`,
/// `restore`, `import`, `index`).
fn brain_arg(cmd: &mut Command) -> Option<&mut String> {
    match cmd {
        Command::Init { path, .. }
        | Command::Unlock { path }
        | Command::RecoveryCode { path }
        | Command::Rekey { path, .. }
        | Command::Info { path, .. }
        | Command::Verify { path, .. }
        | Command::Backup { path, .. }
        | Command::Import { path, .. }
        | Command::Absorb { path, .. }
        | Command::Remember { path, .. }
        | Command::About { path, .. }
        | Command::Boot { path, .. }
        | Command::List { path, .. }
        | Command::Export { path, .. }
        | Command::Inspect { path, .. }
        | Command::Recall { path, .. }
        | Command::Get { path, .. }
        | Command::Update { path, .. }
        | Command::Confirm { path, .. }
        | Command::Why { path, .. }
        | Command::Brief {
            path,
            from_export: None,
            ..
        }
        | Command::Commit { path, .. }
        | Command::DefaultAgent { path, .. }
        | Command::Inbox { path, .. }
        | Command::Stale { path, .. }
        | Command::Dedupe { path, .. }
        | Command::Consolidate { path, .. }
        | Command::Doctor { path, .. }
        | Command::Supersede { path, .. }
        | Command::Forget { path, .. }
        | Command::Stats { path, .. }
        | Command::Ack { path, .. }
        | Command::Post { brain: path, .. }
        | Command::Claim { brain: path, .. }
        | Command::Finding { brain: path, .. }
        | Command::Task { brain: path, .. }
        | Command::Sync { brain: path, .. }
        | Command::Wake { brain: path, .. }
        | Command::Wait { path, .. }
        | Command::Watch { path, .. }
        | Command::Search { path, .. }
        | Command::Snapshots {
            cmd: Some(SnapshotsCmd::Diff { path, .. }),
            ..
        }
        | Command::Snapshots {
            cmd: None, path, ..
        }
        | Command::History { path, .. }
        | Command::Serve { path, .. }
        | Command::Mcp {
            cmd: McpCmd::Install { path, .. },
        }
        | Command::Cache {
            op:
                CacheOp::Get { path, .. }
                | CacheOp::Put { path, .. }
                | CacheOp::Delete { path, .. }
                | CacheOp::Stats { path, .. }
                | CacheOp::Purge { path, .. },
        }
        | Command::Thread {
            cmd:
                ThreadCmd::Ingest { path, .. }
                | ThreadCmd::Export { path, .. }
                | ThreadCmd::Forget { path, .. }
                | ThreadCmd::Start { path, .. }
                | ThreadCmd::List { path, .. }
                | ThreadCmd::Search { path, .. }
                | ThreadCmd::Read { path, .. },
        }
        | Command::Essence {
            cmd:
                EssenceCmd::Render { path, .. }
                | EssenceCmd::Add { path, .. }
                | EssenceCmd::Append { path, .. }
                | EssenceCmd::Update { path, .. }
                | EssenceCmd::Resolve { path, .. }
                | EssenceCmd::Remove { path, .. },
        } => Some(path),
        Command::Policy { cmd, .. } => Some(cmd.path_mut()),
        Command::Pinned { path, .. }
        | Command::Unpin { path, .. }
        | Command::Render { path, .. } => Some(path),
        Command::Link { brain, .. } => Some(brain),
        _ => None,
    }
}

/// v0.16.1: `get <ID>` is `get <project brain> <ID>`: a lone argument
/// moves to the ID, and must be a ULID (so a path given without its ID
/// says so, rather than being read as an id).
fn shift_get_args(cmd: &mut Command) -> std::result::Result<(), String> {
    // v0.17 (CLI-PATHLESS-2): the same for `update` and `essence
    // update|resolve|remove`, whose second argument is a ULID too, and
    // `thread start`, whose second is a thread id.
    // v0.20.2 (G1): with `--key`, a lone argument is the brain's path, and
    // a ULID there means both an id and a key were given.
    if let Command::Get {
        path,
        id,
        key: Some(_),
        ..
    } = cmd
    {
        if id.is_some() || parse_ulid(path).is_ok() {
            return Err("`get` takes a memory's id or `--key`, not both".into());
        }
        return Ok(());
    }
    // v0.21.1: `backup <DIR>` is `backup <project brain> <DIR>`.
    if let Command::Backup { path, to, .. } = cmd {
        if to.is_none() {
            if path.is_empty() {
                return Err("`backup` needs a directory: `mnemo backup [PATH] <DIR>`".into());
            }
            *to = Some(std::mem::take(path));
        }
        return Ok(());
    }
    // v0.23.0: `import --from claude-memory|markdown` allows omitting the brain
    // path (project brain) and, for `claude-memory`, omitting the source path
    // (auto-discovers `~/.claude/projects/<encoded>/memory`). Default `--from jsonl`
    // keeps both `<PATH>` and `<FILE>` required for 100% backward compatibility.
    if let Command::Import {
        path, file, from, ..
    } = cmd
    {
        match from {
            import_cmd::ImportFrom::Jsonl => {
                if path.is_empty() || file.is_none() {
                    return Err(
                        "`import` with `--from jsonl` requires both <PATH> and <FILE> \
                         (required: `mnemo import <PATH> <FILE>`)"
                            .into(),
                    );
                }
            }
            import_cmd::ImportFrom::ClaudeMemory | import_cmd::ImportFrom::Git => {
                if file.is_none() && !path.is_empty() && !path.ends_with(".mnemo") {
                    *file = Some(std::mem::take(path));
                }
            }
            import_cmd::ImportFrom::Markdown => {
                if file.is_none() {
                    if path.is_empty() || path.ends_with(".mnemo") {
                        return Err(
                            "`import --from markdown` requires a source <FILE> or directory: \
                             `mnemo import --from markdown [PATH] <FILE>`"
                                .into(),
                        );
                    }
                    *file = Some(std::mem::take(path));
                }
            }
        }
        return Ok(());
    }
    if let Command::Snapshots {
        path: parent_path,
        cmd: Some(SnapshotsCmd::Diff {
            path, txn_a, txn_b, ..
        }),
        ..
    } = cmd
    {
        if txn_b.is_none() {
            let b = std::mem::take(txn_a);
            let a = std::mem::replace(path, std::mem::take(parent_path));
            *txn_a = a;
            *txn_b = Some(b);
        }
        return Ok(());
    }
    if let Command::Why { path, target, .. } = cmd {
        if target.is_some() {
            return Ok(());
        }
        if path.is_empty() {
            return Err("`why` needs `<REF_OR_QUERY>`: `mnemo why [PATH] <REF_OR_QUERY>`".into());
        }
        if path.ends_with(".mnemo") {
            return Err(format!(
                "`why` takes `[PATH] <REF_OR_QUERY>`: {path:?} looks like a brain's path; \
                 give the ref or query too"
            ));
        }
        *target = Some(std::mem::take(path));
        return Ok(());
    }
    if let Command::Confirm {
        path,
        id_or_key,
        from_commit,
        ..
    } = cmd
    {
        if from_commit.is_some() {
            if id_or_key.is_some() {
                return Err("`confirm` takes an ID/key or `--from-commit`, not both".into());
            }
            return Ok(());
        }
        if id_or_key.is_some() {
            return Ok(());
        }
        if path.is_empty() {
            return Err("`confirm` needs `<ID_OR_KEY>` or `--from-commit <SHA>`".into());
        }
        if path.ends_with(".mnemo") {
            return Err(format!(
                "`confirm` takes `[PATH] <ID_OR_KEY>`: {path:?} looks like a brain's path; \
                 give the record ID or key too"
            ));
        }
        *id_or_key = Some(std::mem::take(path));
        return Ok(());
    }
    if let Command::Get { path, id: None, .. } = cmd {
        if path.is_empty() {
            return Err("`get` needs a memory's id, or `--key <KEY>`".into());
        }
    }
    let (name, path, id, ulid) = match cmd {
        Command::Get { path, id, .. } => ("get", path, id, true),
        Command::Update { path, id, .. } => ("update", path, id, true),
        Command::Unpin { path, id, .. } => ("unpin", path, id, false),
        Command::Ack { path, id, .. } => ("ack", path, id, true),
        Command::Supersede { path, id, .. } => ("supersede", path, id, true),
        Command::Forget { path, id, .. } => ("forget", path, id, true),
        Command::Essence {
            cmd:
                EssenceCmd::Update { path, id, .. }
                | EssenceCmd::Resolve { path, id, .. }
                | EssenceCmd::Remove { path, id, .. },
        } => ("essence", path, id, true),
        Command::Thread {
            cmd: ThreadCmd::Start { path, new, .. },
        } => ("thread start", path, new, false),
        _ => return Ok(()),
    };
    if id.is_some() {
        return Ok(());
    }
    if ulid && parse_ulid(path).is_err() {
        return Err(format!(
            "`{name}` takes `[PATH] <ID>`: with one argument it's the memory's id, and \
             {path:?} isn't one"
        ));
    }
    if !ulid && (path.ends_with(".mnemo") || std::path::Path::new(path.as_str()).is_file()) {
        return Err(format!(
            "`{name}` takes `[PATH] <NEW>`: with one argument it's the new thread id, and \
             {path:?} looks like a brain's path; give the thread id too"
        ));
    }
    *id = Some(std::mem::take(path));
    Ok(())
}

/// Fill in a brain argument that was left out with the project brain.
/// `init` creates the brain's directory (0700); every other command needs
/// the brain to exist, except pathless `serve --mcp` without `-C` (v0.21.2,
/// REV-022.3), which falls back to lazy startup when no brain is found here so
/// the MCP handshake succeeds and binds via `roots/list`. Returns whether it
/// was left out.
fn resolve_brain_arg(cmd: &mut Command, moved: bool) -> std::result::Result<bool, String> {
    if let Command::Init {
        path,
        personal: true,
        ..
    } = cmd
    {
        if !path.is_empty() {
            return Err(
                "`mnemo init --personal` uses ~/.mnemo/personal.mnemo (or $MNEMO_PERSONAL_BRAIN); \
                 omit the positional PATH"
                    .into(),
            );
        }
        let (personal, is_default) = project::personal_path()?;
        if is_default {
            project::refuse_link(&personal)?;
        }
        project::create_personal_dir(&personal, is_default)?;
        *path = personal
            .to_str()
            .ok_or_else(|| format!("{}: the path isn't UTF-8", personal.display()))?
            .to_string();
        return Ok(false);
    }
    let creating = matches!(cmd, Command::Init { .. });
    let allow_unbound = match cmd {
        Command::Serve { mcp: true, .. } => !moved,
        Command::Recall { attach, .. }
        | Command::Why { attach, .. }
        | Command::About { attach, .. }
        | Command::Boot { attach, .. }
        | Command::Doctor { attach, .. } => attach.has_any(),
        Command::Remember { attach, brain, .. }
        | Command::Update { attach, brain, .. }
        | Command::Forget { attach, brain, .. } => {
            attach.has_any()
                && brain
                    .as_deref()
                    .is_some_and(|b| !b.trim().eq_ignore_ascii_case("primary"))
        }
        _ => false,
    };
    let Some(path) = brain_arg(cmd) else {
        return Ok(false);
    };
    if !path.is_empty() {
        return Ok(false);
    }
    let brain = match project::find_with_mode(moved, false, creating) {
        Ok(b) => b,
        Err(e) if allow_unbound && !e.contains("symbolic link") && !e.contains("split-brain") => {
            return Ok(true)
        }
        Err(e) => return Err(e),
    };
    if creating {
        project::create_dir(&brain)?;
    } else if !brain.is_file() {
        if allow_unbound {
            return Ok(true);
        }
        return Err(format!(
            "no project brain at {} yet; create it with `mnemo init` in this workspace",
            brain.display()
        ));
    }
    *path = brain
        .to_str()
        .ok_or_else(|| format!("{}: the path isn't UTF-8", brain.display()))?
        .to_string();
    Ok(true)
}

#[derive(Subcommand)]
enum Command {
    /// Create a new empty encrypted database.
    ///
    /// By default a starter "scaffold" manifest memory is inserted so the
    /// new file is self-describing from birth (visible via `mnemo about`).
    /// Pass `--no-manifest` to skip it for an entirely empty file.
    ///
    /// With no passphrase source (`--passphrase`, `MNEMO_PASSPHRASE`,
    /// `--ask-passphrase`), `init` generates a random 256-bit key and keeps
    /// it in the OS keychain, so every tool opens the brain with nothing
    /// typed. Its recovery code is shown once, at a terminal a person is at
    /// (`mnemo recovery-code` shows it again), on the terminal's alternate
    /// screen so it doesn't stay in scrollback; on Windows the console has
    /// no alternate screen, so the code stays in its scrollback until the
    /// window is cleared or closed. A generated-key `init`
    /// refuses a path that already exists. With no keychain, it fails and
    /// creates nothing: use `--ask-passphrase` or `--key-file`.
    ///
    /// What the keychain protects: it keeps the key out of config files,
    /// dotfile repositories, backups, screen shares and shell history, and
    /// away from other users of the machine. It doesn't keep it from
    /// programs running as you: any of them can read the keychain entry or
    /// run `mnemo recovery-code`. The recovery code is shown only to a
    /// person at a terminal, so it doesn't land in an agent's transcript by
    /// accident, but that isn't a barrier against a program that sets out
    /// to read it. "The key no longer sits in plain text" is the whole
    /// claim.
    Init {
        /// Path to the new `.mnemo` file. Leave it out for this workspace's
        /// brain (`<git-common-dir>/mnemo/project.mnemo` in a git repo, or
        /// `<dir>/.mnemo/project.mnemo` in a non-git folder), found from `-C`,
        /// else `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Embedding dimensionality. The default, 384, is the built-in
        /// embedder's (matches the built-in embedder).
        #[arg(long, default_value_t = 384)]
        dimensions: usize,
        /// Skip the auto-generated scaffold manifest (create an empty file).
        #[arg(long)]
        no_manifest: bool,
        /// Passphrase (else `MNEMO_PASSPHRASE`, or `--ask-passphrase`).
        /// With none of the three, `init` generates a key instead.
        #[arg(long, conflicts_with_all = ["ask_passphrase", "key_file"])]
        passphrase: Option<String>,
        /// Ask for a passphrase twice, without echo, instead of generating a
        /// key.
        #[arg(long, conflicts_with = "key_file")]
        ask_passphrase: bool,
        /// Generate a key and write it to this new file (mode 0600), instead
        /// of keeping it in the keychain.
        #[arg(long, value_name = "PATH")]
        key_file: Option<String>,
        /// Idempotently create the personal brain at `~/.mnemo/personal.mnemo`
        /// (or `$MNEMO_PERSONAL_BRAIN`) with mode 0700 directory permissions
        /// on Unix and symlink refusal.
        #[arg(long)]
        personal: bool,
        /// Non-interactive mode: skip the interactive recovery-code prompt and
        /// print the `human step:` instruction instead.
        #[arg(long = "no-prompt", alias = "yes", short = 'y')]
        no_prompt: bool,
    },
    /// Keep a brain's key in this machine's keychain, from its recovery code.
    ///
    /// The code is read from a prompt (no echo) at a terminal, or from stdin
    /// (`... | mnemo unlock <file>`), never from the command line. A typo is
    /// named by group; a code that doesn't open the file isn't stored.
    Unlock {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
    },
    /// Show a brain's recovery code, from the key store.
    ///
    /// It's shown only to a person at a terminal: stdout and stdin must be
    /// terminals, no agent harness may be driving it, and the code appears
    /// on the controlling terminal after you press Enter, then is cleared.
    RecoveryCode {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
    },
    /// Print database statistics.
    Info {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Re-encrypt the data key under a new passphrase.
    ///
    /// The new passphrase comes from (in priority order) `--new-passphrase`,
    /// the `MNEMO_NEW_PASSPHRASE` env var, or an interactive double-prompt
    /// without echo. The old passphrase follows the same priority chain as
    /// every other command.
    ///
    /// A plain rekey changes the secret that opens this file from now on;
    /// anyone who had the file and the old secret can still read it and
    /// later writes. Use `--rotate` to revoke (after a suspected passphrase
    /// leak, say). Rotation can't erase old ciphertext that flash storage
    /// still holds in blocks it hasn't reused.
    ///
    /// `--new-key` keeps the new key in the keychain before the rekey
    /// commits, and shows its recovery code first, at a terminal. No OS
    /// keychain promises its write is on disk when it returns, so when the
    /// code can't be shown (not a terminal, or an agent harness), `--new-key`
    /// refuses unless `--new-key-file` also writes the key to a new file:
    /// otherwise a power cut could leave the key nowhere.
    Rekey {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Unlock with a raw key (32 bytes, 64 hex digits or a recovery
        /// code) instead of a passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
        /// The new passphrase. Omit to be prompted twice without echo.
        #[arg(long, conflicts_with = "new_key")]
        new_passphrase: Option<String>,
        /// Generate a new key instead of a new passphrase, keep it in the
        /// key store, and show its recovery code (at a terminal).
        #[arg(long)]
        new_key: bool,
        /// Also keep a new passphrase in the key store.
        #[arg(long, conflicts_with = "new_key")]
        store: bool,
        /// With `--new-key`, also write the new key to this new file (mode
        /// 0600).
        #[arg(long, value_name = "PATH", requires = "new_key")]
        new_key_file: Option<String>,
        /// Also rotate the data key: rekey, then compact, which rewrites the
        /// file under a fresh data key. The old passphrase then opens no
        /// copy of the file made from now on, and no earlier copy opens with
        /// the new one. Takes as long as `compact` (history is dropped).
        #[arg(long)]
        rotate: bool,
    },
    /// Rebuild the file, dropping tombstoned and expired memories. Writes v9,
    /// so this is also how a v8 (or older) file is converted: older v8 files
    /// open read-only until compacted.
    Compact {
        /// Path to the `.mnemo` file.
        path: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
        /// Drop stored embedding vectors from archived thread turns (keeps
        /// keyword/BM25 turn search and full vectors on all facts).
        #[arg(long)]
        drop_turn_vectors: bool,
    },
    /// Merge two diverged copies of one brain into a new file.
    ///
    /// The copies are read, never changed: merge copies of a brain, not the
    /// brain in use, since each copy is held for readers for the whole merge.
    /// The output takes the first copy's secret, salt and KDF settings with a
    /// new data key, like `compact`. A delete in either copy wins; an edit
    /// made in one copy wins over the copy that didn't change it; edits made
    /// in both keep the newer and flag the conflict (`about` counts them,
    /// `inspect` lists them). Refused, with the reason and exit 1, when the
    /// copies aren't one brain, their embedders differ, a copy is older than
    /// format 9, or the output exists.
    ///
    /// The second copy's secret is its own flag; without one, a copy whose key
    /// is in the key store is found by its own salt, else the first copy's
    /// secret opens it too.
    Merge {
        /// The first copy.
        a: String,
        /// The second copy.
        b: String,
        /// The new file. Refused if anything is at the path.
        #[arg(short = 'o', long = "out", value_name = "PATH")]
        out: String,
        /// Unlock the first copy with a raw key (32 bytes, 64 hex digits or
        /// a recovery code) instead of a passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        /// The first copy's passphrase.
        #[arg(long)]
        passphrase: Option<String>,
        /// Unlock the second copy with a raw key, when its secret differs
        /// from the first's (a copy rekeyed since).
        #[arg(long, value_name = "PATH", conflicts_with = "b_passphrase")]
        b_key_file: Option<String>,
        /// The second copy's passphrase, when it differs from the first's.
        /// Without a flag, the second copy's secret is `MNEMO_B_PASSPHRASE`,
        /// else its own key-store entry, else the first copy's; when that
        /// doesn't open it, `merge` asks at a terminal.
        #[arg(long)]
        b_passphrase: Option<String>,
        /// `table` (default) or `json`, with the ids of the records each
        /// copy alone held, the ones flagged and the ones removed.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// Copy the brain, still encrypted, to `<DIR>/mnemo-YYYY-MM-DD.mnemo`
    /// (today's local date), check the copy, and keep the newest `--keep`.
    ///
    /// The copy is taken under the brain's shared lock: sessions reading it
    /// carry on, and a write waits for the copy (up to `--wait`). It goes to a
    /// temp file in DIR, is synced and checked as `verify` does (every record
    /// decrypts and decodes), then renamed into place, so a second backup the
    /// same day replaces that day's copy and a copy that fails its check
    /// changes nothing. DIR is created (mode 700) if it's missing, and the
    /// copy is mode 600.
    ///
    /// The copy is encrypted with the brain's key. Keep the key's backup, the
    /// recovery code (`mnemo recovery-code`), apart from it, in a password
    /// manager, never in DIR. Refuses a DIR inside a git working tree, the
    /// brain's own directory, and a brain with work a process left unfinished
    /// (`mnemo verify --recover` finishes it).
    Backup {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// The backup directory.
        #[arg(value_name = "DIR")]
        to: Option<String>,
        /// How many dated copies DIR keeps, the new one included. Older files
        /// named `mnemo-YYYY-MM-DD.mnemo` past it are removed, and nothing
        /// else in DIR is touched.
        #[arg(long, default_value_t = 3)]
        keep: usize,
        /// `table` (default) or `json`.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Embed every live memory again with a new embedder, and record its
    /// identity.
    ///
    /// A compaction with new vectors: it holds the file's exclusive lock
    /// (waiting `--wait`, like `compact`) for the whole run, embedding
    /// included, writes a temp copy with the same salt and renames it over the
    /// file. An interrupted run leaves the old file whole, so the file never
    /// has two identities or mixed vectors. It also rebuilds the keyword index
    /// with the current tokenizer, and drops snapshot history as compaction
    /// does.
    Reembed {
        /// Path to the `.mnemo` file.
        path: String,
        /// The new embedder's command (the `remember --embed-cmd` protocol).
        /// Without it, the file moves to the built-in embedder.
        #[arg(long, requires = "embed_name")]
        embed_cmd: Option<String>,
        /// The new embedder's identity name.
        #[arg(long, requires = "embed_cmd")]
        embed_name: Option<String>,
        /// Whether the new embedder returns unit-normalized vectors.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The new embedder's query convention, if it embeds queries
        /// differently (see `remember --embed-query`).
        #[arg(long)]
        embed_query: Option<String>,
        /// The new embedder's width, when it differs from the file's.
        #[arg(long)]
        embed_dims: Option<usize>,
        /// Per-request timeout for the embedder (seconds; default 60).
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Decrypt and re-verify every live record.
    Verify {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
        /// Open the file read-write once first, which finishes a write a
        /// process left pending (its write-ahead log) or repairs a torn
        /// header, and changes no record; then verify. Use it when a read-only
        /// open says to open read-write once to fix, as a merge's refusal of
        /// an input copy does.
        #[arg(long)]
        recover: bool,
    },
    /// Import memories from JSON Lines, local git history, Claude Code auto-memory,
    /// or Markdown files.
    ///
    /// Default (`--from jsonl`): each line is `{"content": "...", "vector": [..],
    /// "memory_type": "semantic", "agent_id": "...", "importance": 0.5}`.
    /// With `--from git`: mines local git reverts and high-signal rationale
    /// commits, staged as `[Hypothesis]` with deterministic commit keys.
    /// With `--from claude-memory`: imports `~/.claude/projects/<encoded>/memory`
    /// (auto-discovered when omitted, or an explicit path) using deterministic
    /// keys and secret redaction.
    /// With `--from markdown`: imports a single `.md` file (splitting on `##` H2
    /// headings when >1 H2 section exists) or walks a directory of `.md` files.
    Import {
        /// Path to the `.mnemo` file. Optional for `--from git`,
        /// `--from claude-memory`, and `--from markdown` (defaults to this
        /// project's brain).
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Source file or directory to import. Required for `--from jsonl` and
        /// `--from markdown`; optional for `--from git` (defaults to this git
        /// repository) and `--from claude-memory` (auto-discovers
        /// `~/.claude/projects/<encoded>/memory`).
        file: Option<String>,
        /// Source format: `jsonl` (default), `git`, `claude-memory`, or `markdown`.
        #[arg(long, value_enum, default_value_t = import_cmd::ImportFrom::Jsonl)]
        from: import_cmd::ImportFrom,
        /// Override the default key prefix (`import.claude`, `import.md`, or git key namespace).
        #[arg(long)]
        prefix: Option<String>,
        /// Maximum git commits to scan (for `--from git`; default 200).
        #[arg(long, default_value_t = import_cmd::DEFAULT_GIT_LIMIT)]
        limit: usize,
        /// Only scan git commits from the last N days (for `--from git`; default 90, 0 for all).
        #[arg(long, default_value_t = import_cmd::DEFAULT_GIT_SINCE_DAYS)]
        since_days: u64,
        /// Maximum items to stage after deterministic priority ranking (for `--from git`; default 35).
        #[arg(long, default_value_t = import_cmd::DEFAULT_MAX_ITEMS)]
        max_items: usize,
        /// Preview what would be added, updated, unchanged, or skipped without
        /// writing to the brain (strictly read-only).
        #[arg(long)]
        dry_run: bool,
        /// Output a structured JSON report (shorthand for `--format json`).
        #[arg(long)]
        json: bool,
        /// Output format: `text` (default) or `json`.
        #[arg(long, value_enum, default_value_t = import_cmd::ImportFormat::Text)]
        format: import_cmd::ImportFormat,
        /// Store imported memories under this agent slot (defaults to the brain's
        /// default agent).
        #[arg(long)]
        agent: Option<String>,
        /// External embedder command (replaces the built-in embedder for
        /// `git`, `claude-memory`, and `markdown`).
        #[arg(long)]
        embed_cmd: Option<String>,
        /// Embedder name for `--embed-cmd`.
        #[arg(long)]
        embed_name: Option<String>,
        /// L2-normalize vectors produced by `--embed-cmd`.
        #[arg(long)]
        embed_normalize: bool,
        /// Query convention string for `--embed-cmd`.
        #[arg(long)]
        embed_query: Option<String>,
        /// Timeout in seconds for `--embed-cmd`.
        #[arg(long, default_value_t = 30)]
        embed_timeout: u64,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Bootstrap a project brain from local git history, repository ADRs, and
    /// Claude Code auto-memory, staging every mined item as `[Hypothesis]`.
    ///
    /// Combines local `git log` reverts and rationale commits, repository ADRs
    /// (`docs/adr/`, `ADR/`, `DECISIONS.md`), and worktree-aware Claude Code
    /// auto-memory (`~/.claude/projects/<encoded>/memory`) in one idempotent,
    /// secret-redacted batch. Never auto-promotes staged items to `[Fact]` —
    /// confirm keepers with `mnemo confirm <key>` or `mnemo inspect`.
    Absorb {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Preview what would be staged without writing to the brain (strictly read-only).
        #[arg(long)]
        dry_run: bool,
        /// Maximum git commits to scan (default 200).
        #[arg(long, default_value_t = import_cmd::DEFAULT_GIT_LIMIT)]
        limit: usize,
        /// Only scan git commits from the last N days (default 90; 0 for all).
        #[arg(long, default_value_t = import_cmd::DEFAULT_GIT_SINCE_DAYS)]
        since_days: u64,
        /// Maximum total items to stage after deterministic priority ranking (default 35).
        #[arg(long, default_value_t = import_cmd::DEFAULT_MAX_ITEMS)]
        max_items: usize,
        /// Skip local git history mining.
        #[arg(long)]
        no_git: bool,
        /// Skip repository ADR and `DECISIONS.md` discovery.
        #[arg(long)]
        no_docs: bool,
        /// Skip Claude Code auto-memory discovery.
        #[arg(long)]
        no_claude: bool,
        /// Output a structured JSON report (shorthand for `--format json`).
        #[arg(long)]
        json: bool,
        /// Output format: `text` (default) or `json`.
        #[arg(long, value_enum, default_value_t = import_cmd::ImportFormat::Text)]
        format: import_cmd::ImportFormat,
        /// Store absorbed memories under this agent slot (defaults to the brain's
        /// default agent).
        #[arg(long)]
        agent: Option<String>,
        /// External embedder command (replaces the built-in embedder).
        #[arg(long)]
        embed_cmd: Option<String>,
        /// Embedder name for `--embed-cmd`.
        #[arg(long)]
        embed_name: Option<String>,
        /// L2-normalize vectors produced by `--embed-cmd`.
        #[arg(long)]
        embed_normalize: bool,
        /// Query convention string for `--embed-cmd`.
        #[arg(long)]
        embed_query: Option<String>,
        /// Timeout in seconds for `--embed-cmd`.
        #[arg(long, default_value_t = 30)]
        embed_timeout: u64,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Store a single memory from text. It's embedded with the built-in
    /// embedder (fetched on first use, see `mnemo embedder`), or with an
    /// external command given by `--embed-cmd`: spawned once, it reads one
    /// JSON string per line from stdin and writes one JSON float array per
    /// line to stdout.
    Remember {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Content to remember.
        #[arg(long)]
        text: String,
        /// Memory type: `semantic`, `episodic`, `procedural`, or
        /// `working`.
        #[arg(long, default_value = "semantic")]
        r#type: String,
        /// Optional importance weight (0.0–1.0; defaults to 0.5).
        #[arg(long)]
        importance: Option<f32>,
        /// Optional agent id to scope the memory to. Left out: the brain's
        /// default agent (`mnemo default-agent`), else `default`.
        #[arg(long)]
        agent: Option<String>,
        /// Optional JSON object of extra metadata key/values.
        #[arg(long)]
        metadata: Option<String>,
        #[command(flatten)]
        fresh: FreshArgs,
        /// Expire this memory after a duration (e.g. `7d`, `24h`, `30m`, `2w`,
        /// or whole seconds). Unified onto `ttl_secs`.
        #[arg(long, value_name = "DURATION")]
        expires: Option<String>,
        /// Optional upsert key. When set, this `remember` behaves as a keyed
        /// write: if a live memory already holds this `(scope_owner, key)`
        /// slot, the prior record is marked `_mnemo.superseded_by` and a new
        /// record is inserted; if the incoming content, type, importance and
        /// user metadata match the live record exactly, the write is a no-op
        /// and nothing is changed. Prefer `--key` for facts that replace
        /// earlier ones (versions, current status, user preferences). Prints
        /// the id plus one of `added`/`superseded`/`unchanged` on stdout.
        #[arg(long)]
        key: Option<String>,
        /// With `--key`: the id of a memory written without a key, which this
        /// write adopts as the key's first version and supersedes: it stops
        /// showing in recall but stays in `mnemo history --key`. Matching
        /// content adopts it as is (`updated`).
        #[arg(long, requires = "key", value_name = "ID")]
        supersedes: Option<String>,
        /// Embedder command, in place of the built-in embedder.
        /// Shell-style quoted but **not** executed via a shell — e.g.
        /// `"python3 embedder.py"` or `"my-embed --model=foo"`. Protocol:
        /// child reads one JSON string per line from stdin, writes one JSON
        /// array of floats per line to stdout, flushes after each reply.
        #[arg(long, requires = "embed_name")]
        embed_cmd: Option<String>,
        /// Embedder identity recorded on the scaffold manifest (with
        /// `--embed-cmd`). The first `remember`/`recall` on a fresh file
        /// writes this name; later calls on the same file must pass the same
        /// name or `set_embedder` refuses with an identity mismatch.
        #[arg(long, requires = "embed_cmd")]
        embed_name: Option<String>,
        /// Whether the embedder returns unit-normalized vectors
        /// (defaults to `true`; set `--embed-normalize=false` for
        /// embedders that return raw dot-space vectors).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The embedder embeds queries differently from documents, under this
        /// convention name (recorded in the file's embedder identity, which
        /// must match). The command then gets each request as
        /// `{"kind":"query"|"document","text":…}` instead of a JSON string.
        #[arg(long)]
        embed_query: Option<String>,
        /// Per-request timeout for the embedder (seconds; default 60).
        /// A silent-but-alive child trips this deadline deterministically
        /// (PR 10b.2). A short timeout bounds CLI/MCP latency when the
        /// embedder misbehaves.
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        #[command(flatten)]
        attach: AttachArgs,
        /// Target brain alias for this write (`primary` or a `:rw` attached
        /// brain; `:ro` attachments are refused and never fall back to
        /// primary).
        #[arg(long, value_name = "ALIAS")]
        brain: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Build, rebuild, or drop the approximate-nearest-neighbour index.
    Index {
        /// Path to the `.mnemo` file.
        path: String,
        #[arg(long)]
        passphrase: Option<String>,
        /// Drop the existing index instead of building one.
        #[arg(long, conflicts_with = "rebuild")]
        drop: bool,
        /// Rebuild the ANN index from scratch using auto-defaults for the
        /// current corpus size (re-clusters centroids and retrains the PQ
        /// codebook, undoing cluster drift as memories grow). Mutually
        /// exclusive with `--drop`.
        #[arg(long, conflicts_with = "drop")]
        rebuild: bool,
        /// IVF partitions (0 = auto, ~sqrt of memory count).
        #[arg(long, default_value_t = 0)]
        partitions: usize,
        /// PQ subspaces (0 = auto, ~8 dims each).
        #[arg(long, default_value_t = 0)]
        subspaces: usize,
        /// Partitions probed per query (0 = auto; computed from the
        /// partition count on every recall).
        #[arg(long, default_value_t = 0)]
        n_probe: usize,
        /// Candidates reranked exactly per query (0 = auto; scales
        /// with the live vector count).
        #[arg(long, default_value_t = 0)]
        n_rerank: usize,
    },
    /// Run an exact nearest-neighbour search.
    ///
    /// Provide the query vector via exactly one of `--query` (inline) or
    /// `--query-file` (file path; use `-` for stdin). Files may contain a
    /// JSON array of floats, comma-separated floats, or whitespace /
    /// newline-separated floats — the parser auto-detects.
    Search {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Query vector as comma-separated floats, e.g. `0.1,0.2,0.9`.
        /// Mutually exclusive with `--query-file`.
        #[arg(long, conflicts_with = "query_file")]
        query: Option<String>,
        /// Path to a file containing the query vector (`-` for stdin).
        /// Accepts a JSON array, comma-separated floats, or one float
        /// per line. Mutually exclusive with `--query`.
        #[arg(long, conflicts_with = "query")]
        query_file: Option<String>,
        #[arg(long, default_value_t = 5)]
        top_k: usize,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Self-describing briefing — print the database's onboarding memories.
    ///
    /// Surfaces memories tagged `metadata.area = "onboarding"` (most important
    /// first), prefixed by a one-line stats summary. This is how a fresh
    /// agent — yours or someone else's — gets oriented to a `.mnemo` file
    /// using only the file itself and its passphrase, with no external docs.
    ///
    /// A canonical entry tagged `metadata.topic = "manifest"` is treated as
    /// the headline orientation point.
    About {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Print only the manifest memory (topic=manifest), no other onboarding entries.
        #[arg(long)]
        manifest_only: bool,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[command(flatten)]
        attach: AttachArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Single-call budgeted cold-start packet for a persona (identity, live
    /// memory counts, project essence, unread inbox without marking seen,
    /// tasks, active claims, and latest thread essence). Strictly read-only.
    Boot {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Maximum UTF-8 bytes for the rendered packet (default 6000, max 16384).
        #[arg(long, value_name = "BYTES")]
        budget: Option<usize>,
        /// Explicit thread id whose own essence to include (defaults to the
        /// agent's latest thread essence).
        #[arg(long, value_name = "ID")]
        thread: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, value_enum, default_value_t = BootFormat::Text)]
        format: BootFormat,
        #[command(flatten)]
        who: AsArgs,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[command(flatten)]
        attach: AttachArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Fetch a single memory by its ULID, or a keyed fact's live version
    /// with `--key`.
    Get {
        /// Path to the `.mnemo` file, then the memory's ULID. With one
        /// argument it's the ULID, and the brain is this project's
        /// (`<git-common-dir>/mnemo/project.mnemo`), as for `recall`. With
        /// `--key`, the path alone, or nothing.
        #[arg(value_name = "PATH", default_value = "", hide_default_value = true)]
        path: String,
        /// ULID of the memory to fetch (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// The live version of this keyed fact (`release-order`), from the
        /// slot `history --key` walks.
        #[arg(long, conflicts_with = "id")]
        key: Option<String>,
        /// With `--key`: the private slot for this agent (default: the
        /// brain's default agent).
        #[arg(long, requires = "key", conflicts_with = "shared")]
        agent: Option<String>,
        /// With `--key`: the shared slot (one per file).
        #[arg(long, requires = "key", conflicts_with = "agent")]
        shared: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Show agent, session, timestamps, importance, scope, and metadata.
        #[arg(long)]
        verbose: bool,
        /// Include the embedding vector (json only; tables always omit it).
        #[arg(long)]
        vector: bool,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Post a message to an agent (`worker-a`), a role (`role:worker`) or
    /// everyone (`all`). It's information, never authority. Prints its id and
    /// hop count.
    Post {
        /// An agent id, `role:<role>`, or `all`.
        to: String,
        /// One line.
        subject: String,
        /// The body (at most 8 KB; a longer one belongs in a fact, named in
        /// `--refs`).
        #[arg(long, default_value = "")]
        body: String,
        /// Record ids, a PR number, an entry's title (comma-separated).
        #[arg(long, value_delimiter = ',')]
        refs: Vec<String>,
        /// The conversation this replies in (from the message you answer).
        #[arg(long)]
        conversation: Option<String>,
        #[command(flatten)]
        who: AsArgs,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Your messages: those to you, your role or everyone, not yet acked
    /// (`--all` for every one). Listing marks them seen.
    Inbox {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Acked ones too.
        #[arg(long)]
        all: bool,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        /// Delete messages acked more than `--days` (default 30) days ago,
        /// and list nothing.
        #[arg(long)]
        prune: bool,
        /// With `--prune`: how old an acked message must be.
        #[arg(long, default_value_t = 30, requires = "prune")]
        days: u32,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Ack a message (`unread → acked`), with an optional note.
    Ack {
        /// Path to the `.mnemo` file, then the message's ULID. With one
        /// argument it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// The message's ULID (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Mark an unkeyed memory superseded by a newer one, so recall and `about`
    /// leave it out, as they leave out an old keyed version. `--by` takes the
    /// newer memory's ULID, or a key (its live version). A keyed memory, an
    /// engine record (a turn, essence item, task, message or finding) and the
    /// manifest are refused.
    Supersede {
        /// Path to the `.mnemo` file, then the old memory's ULID. With one
        /// argument it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// The old memory's ULID (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// The newer memory: its ULID, or a key (`roadmap-order`), whose live
        /// version in the default agent's slot is used.
        #[arg(long, value_name = "ID|KEY")]
        by: String,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Forget one memory by its ULID, as the MCP `forget` tool does: it leaves
    /// every read, a tombstone records the delete, and a merge removes it from
    /// every copy it meets. This is how to settle a merge's conflict copy you
    /// don't want. A thread's turns go with `thread forget`; a review finding
    /// is refused (triage it `rejected`). `compact` reclaims the space.
    Forget {
        /// Path to the `.mnemo` file, then the memory's ULID. With one
        /// argument it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// The memory's ULID (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[command(flatten)]
        who: AsArgs,
        #[command(flatten)]
        attach: AttachArgs,
        /// Target brain alias for this forget (`primary` or a `:rw` attached
        /// brain; `:ro` attachments are refused and never fall back to
        /// primary).
        #[arg(long, value_name = "ALIAS")]
        brain: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// What the MCP `stats` tool returns: the memory count, the file's size,
    /// the index, the snapshots and the page cache.
    Stats {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// The stale records, oldest first: past their review date, or older than
    /// their kind's default (essence `state` and `next` 14 days, `open` 30; an
    /// `active` task with no update 3, a `blocked` one 7; an unread message
    /// 3). `--mine` keeps yours (`--as`, else `MNEMO_AGENT`).
    Stale {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Only those that are yours: your tasks, your messages, what you
        /// wrote.
        #[arg(long)]
        mine: bool,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Detect near-duplicate live facts and optionally merge them by
    /// superseding older unkeyed duplicates.
    ///
    /// Strictly read-only dry-run by default; pass `--apply` to supersede
    /// older duplicates via `_mnemo.superseded_by` (never hard-deletes).
    /// Requires cosine >= `--threshold` (default 0.94), normalized token
    /// Jaccard >= 0.55, exact identifier/version/numeric match, and identical
    /// visibility & agent scope; never merges across distinct explicit keys.
    Dedupe {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Minimum cosine similarity in (0.0, 1.0] (default 0.94).
        #[arg(long, default_value_t = mnemo_engine::DEFAULT_DEDUPE_COSINE_THRESHOLD)]
        threshold: f32,
        /// Minimum normalized token Jaccard similarity in [0.0, 1.0] (default 0.55).
        #[arg(long, default_value_t = mnemo_engine::DEFAULT_DEDUPE_JACCARD_THRESHOLD)]
        jaccard: f32,
        /// Supersede detected older unkeyed duplicates in place (default is a
        /// strictly read-only dry-run).
        #[arg(long)]
        apply: bool,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Visibility levels to scan: `public`, `team`, `private`, or `all`
        /// (comma-separated; default `public,team`).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Strictly read-only 4-phase memory consolidation prep (`Orient -> Gather
    /// -> Deltas -> Verify`).
    ///
    /// Zero external LLM API keys, zero brain mutation. Gathers unconsolidated
    /// non-marker thread turns, near-duplicate fact clusters, and stale /
    /// expired / git-drifted facts into a bounded packet for an agent or human
    /// to emit discrete keyed deltas (`remember --key`, `dedupe --apply`).
    Consolidate {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Show consolidation candidates in a strictly read-only 4-phase packet
        /// (also the default behavior; kept explicit for clarity).
        #[arg(long)]
        candidates: bool,
        /// Include turns since a duration ago (`7d`, `24h`), date
        /// (`2026-12-01`), or unix seconds.
        #[arg(long, value_name = "WHEN")]
        since: Option<String>,
        /// Byte budget for the rendered packet (default 8192).
        #[arg(long, default_value_t = mnemo_engine::DEFAULT_CONSOLIDATE_BUDGET_BYTES)]
        budget: usize,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Strictly read-only brain health, curation, and security hygiene checks.
    ///
    /// Checks storage/format/snapshots (plus full page decrypt verify with
    /// `--verify`), stale/expired/git-drifted facts, unresolved merge
    /// conflicts, near-duplicate fact clusters, unverified accepted findings
    /// (count only, preserving unverified SECURITY privacy), marker-only turn
    /// bloat, git tracking hygiene (`.claude/settings.local.json`,
    /// `MEMORY.md`, `*.mnemo`), and stale running binary notice.
    Doctor {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Also decrypt and verify every live page (`mnemo verify`).
        #[arg(long)]
        verify: bool,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[command(flatten)]
        attach: AttachArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Wait until the brain has work that may wake you, then print it and exit
    /// 0.
    ///
    /// The work is what wakes a session at the end of a turn: a pre-approved
    /// task ready for your role, or a message to you by id (not to your role
    /// or `all`), within the wake-up limits (up to 12 wake-ups an hour and 60
    /// s apart; `mnemo wake pause` stops them all). It's marked `delivered`
    /// and printed as ids, senders and task names, never a message's text:
    /// call `inbox`. Delivery is at most once.
    ///
    /// Run it as a background command (Claude Code, Google Antigravity): its
    /// exit starts a turn in an idle session. Start it again after every exit
    /// 0, never after 1 or 4. It checks the file once a second without holding
    /// it, and starting a new one for the same agent retires the old one.
    ///
    /// Exit codes: 0 woken; 1 it can't wait (no agent, `MNEMO_WAKE=off`, no
    /// key or a wrong one, an old format, a refused network or synced folder,
    /// a missing file); 3 `--timeout` passed; 4 a newer `mnemo wait` for the
    /// same agent took over, or the process that started it is gone.
    Wait {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Give up after this long (`30s`, `10m`; exit 3). Keep it at least
        /// 10 s under a tool's own time limit.
        #[arg(long, value_name = "DURATION", value_parser = parse_wait)]
        timeout: Option<std::time::Duration>,
        /// One JSON object: the agent, the tasks (id, slug) and the
        /// messages (id, from).
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Live read-only terminal dashboard showing agents, live waiters,
    /// milestone progress, tasks, inbox, and findings (`--once` for a single
    /// snapshot, `--format json` for machine-readable output).
    Watch {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Print a single snapshot and exit.
        #[arg(long)]
        once: bool,
        /// Refresh interval in seconds (default 2).
        #[arg(long, value_name = "SECS", default_value_t = 2)]
        interval: u64,
        /// Output format: `text` (default) or `json`.
        #[arg(long, value_enum, default_value_t = watch::WatchFormat::Text)]
        format: watch::WatchFormat,
        /// Do not use inline cursor-up redraw in live mode; print frames sequentially.
        #[arg(long)]
        no_clear: bool,
        /// Override terminal column width (for narrow panes or testing).
        #[arg(long, value_name = "COLS")]
        width: Option<usize>,
        /// Read the 32-byte key from this file (hex, raw bytes, or recovery code).
        #[arg(long, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// The wake-up kill switch for every session of this brain: `pause`,
    /// `resume`, or `status` (also `MNEMO_WAKE` and the `crossSessionInbound`
    /// settings it can see). Paused, nothing wakes an agent; the per-turn hook
    /// and the brief still show its work.
    Wake {
        #[command(subcommand)]
        cmd: WakeCmd,
        #[command(flatten)]
        who: AsArgs,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Manage and inspect the inside-brain `policy.privacy` record (`show`,
    /// `set`, `add`, `remove`, `check`, `reset`) and workspace `.mnemoignore`.
    /// Weakening, removing, or resetting rules requires an interactive TTY.
    Policy {
        #[command(subcommand)]
        cmd: policy_cmd::PolicyCmd,
        /// Read the 32-byte key from this file (hex, raw bytes, or recovery code).
        #[arg(long, global = true, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Deterministic zero-omission read of pinned invariants (`_mnemo.pinned =
    /// true`). Fails loudly on overflow unless `--unlimited`.
    Pinned {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Filter pinned invariants to a single `--pin-scope` name.
        #[arg(long)]
        scope: Option<String>,
        /// Maximum rendered UTF-8 bytes (default 8192). Fails loudly on overflow.
        #[arg(long)]
        budget: Option<usize>,
        /// Emit all matching pinned invariants regardless of byte budget.
        #[arg(long)]
        unlimited: bool,
        /// Output format: `text` (default) or `json`.
        #[arg(long, value_enum, default_value = "text")]
        format: v0280_cmd::SimpleOutputFormat,
        #[arg(long, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Clear `_mnemo.pinned` and `_mnemo.pin_scope` on a live fact by ULID or
    /// live key.
    Unpin {
        /// Path to the `.mnemo` file, then ULID or key. With one argument, uses
        /// this project's brain.
        #[arg(value_name = "PATH")]
        path: String,
        /// ULID or live key of the memory to unpin (when PATH is given).
        #[arg(value_name = "ID|KEY")]
        id: Option<String>,
        #[arg(long, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Link external canonical source-of-truth files (SQLite ledgers, CSV
    /// tables, specs) into `.mnemo` without duplicating bytes.
    ///
    /// Note: SQLite databases in WAL mode may write changes to sibling
    /// `*.db-wal` / `*.db-shm` files before checkpointing into the main file.
    Link {
        #[command(subcommand)]
        cmd: Option<v0280_cmd::LinkCmd>,
        /// File path inside the workspace to link (`mnemo link <PATH> --role canonical`).
        #[arg(value_name = "FILE")]
        file: Option<String>,
        /// Link role (currently `canonical`).
        #[arg(long, default_value = "canonical")]
        role: String,
        /// Optional logical scope (e.g., `finance`, `legal`).
        #[arg(long)]
        scope: Option<String>,
        /// Optional note describing what this canonical source holds.
        #[arg(long)]
        note: Option<String>,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long, global = true, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Project live memories into a Markdown table, RFC-4180 CSV, or an
    /// Obsidian- and GitHub-compatible 5-file Markdown wiki (`--wiki <DIR>`).
    Render {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Write an Obsidian- and GitHub-compatible 5-file Markdown wiki mirror
        /// (`index.md`, `decisions.md`, `dead-ends.md`, `invariants.md`,
        /// `hypotheses.md`) into `<DIR>`. Mutually exclusive with `--prefix`,
        /// `--pinned`, `--scope`, `--columns`, `--format csv`, and `--out`.
        #[arg(
            long,
            value_name = "DIR",
            conflicts_with_all = ["prefix", "pinned", "scope", "columns", "out"]
        )]
        wiki: Option<String>,
        /// Project all live keyed facts whose key starts with this prefix.
        #[arg(long)]
        prefix: Option<String>,
        /// Project all live pinned invariants (`_mnemo.pinned = true`).
        #[arg(long)]
        pinned: bool,
        /// Optional `--pin-scope` filter (with `--pinned`).
        #[arg(long)]
        scope: Option<String>,
        /// Comma-separated fixed columns (default: `key,epistemic,content,refs,updated_at`).
        #[arg(long)]
        columns: Option<String>,
        /// Output format: `markdown` (default) or `csv`.
        #[arg(long, value_enum, default_value = "markdown")]
        format: v0280_cmd::RenderCliFormat,
        /// Atomic output file path (refuses `.mnemoignore`, `protect.read_only`, and symlink escapes).
        #[arg(long, value_name = "FILE")]
        out: Option<String>,
        #[arg(long, value_name = "KEY_FILE")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Encrypted change-set sync through a shared folder (`init`, `clone`,
    /// `new-replica`, `rebind`, `set-dir`, `export`, `import`, `sync`,
    /// `status`). Every subcommand supports `--format text|json`.
    Sync {
        #[command(subcommand)]
        cmd: sync_cmd::SyncCmd,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            conflicts_with = "passphrase"
        )]
        key_file: Option<String>,
        #[arg(long, global = true)]
        passphrase: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, global = true, value_enum, default_value_t = sync_cmd::SyncFormat::Text)]
        format: sync_cmd::SyncFormat,
    },
    /// The work queue the agents share. `next` takes the oldest task for your
    /// role (or one whose owner's claim lapsed) and prints its slug and claim
    /// token; `update` moves yours along. A task is information, never
    /// authority.
    Task {
        #[command(subcommand)]
        cmd: TaskCmd,
        #[command(flatten)]
        who: AsArgs,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Claims, so two agents don't do one thing. A claim is a record, not a
    /// lock, and it's advisory. `take` prints a token that `renew`, `release`
    /// and `check` need; `check` before anything irreversible. Exits 1 when a
    /// topic is held by another agent or a token is lost.
    Claim {
        #[command(subcommand)]
        cmd: ClaimCmd,
        #[command(flatten)]
        who: AsArgs,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Review findings: a Reviewer adds and verifies, the Planner triages
    /// (`add`, `triage`, `verify`, `list`, `get`).
    Finding {
        #[command(subcommand)]
        cmd: FindingCmd,
        #[command(flatten)]
        who: AsArgs,
        /// The brain's path. Left out, this project's brain.
        #[arg(
            long,
            global = true,
            value_name = "PATH",
            default_value = "",
            hide_default_value = true
        )]
        brain: String,
        #[arg(long, global = true)]
        passphrase: Option<String>,
    },
    /// Show, set or clear the agent a write that names none is made for (the
    /// manifest's `_mnemo.default_agent`). The CLI and the MCP server use it
    /// in place of `default`.
    DefaultAgent {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// The agent id to set (1 to 64 of letters, digits, `.`, `_`, `-`).
        /// Left out, it prints the current one.
        #[arg(long, conflicts_with = "clear")]
        set: Option<String>,
        /// Clear it: writes that name no agent go to `default` again.
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Browse all live memories.
    List {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Restrict to these memory types (comma-separated:
        /// `episodic,semantic,procedural,working`).
        #[arg(long, value_name = "T[,T...]")]
        r#type: Option<String>,
        /// Restrict to a single agent ID.
        #[arg(long)]
        agent: Option<String>,
        /// Maximum rows to print (default: all).
        #[arg(long)]
        limit: Option<usize>,
        /// Skip this many rows before printing.
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        /// Sort order: `created`, `importance`, or `id`.
        #[arg(long, default_value = "created")]
        sort: String,
        /// Include the embedding vector (json/jsonl only).
        #[arg(long)]
        vector: bool,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Export the live memories as readable plaintext (Markdown or JSON
    /// Lines). Opens the file read-only. Writes to stdout unless `-o` is
    /// given, and warns on stderr that the output isn't encrypted. Vectors
    /// are left out; `--git` makes the output diff-clean (ordered by key,
    /// then id; no thread turns and no access stats).
    Export {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Output format.
        #[arg(long, value_enum, default_value_t = export::ExportFormat::Markdown)]
        format: export::ExportFormat,
        /// Restrict to these memory types (comma-separated:
        /// `episodic,semantic,procedural,working`).
        #[arg(long, value_name = "T[,T...]")]
        r#type: Option<String>,
        /// Restrict to a single agent ID.
        #[arg(long)]
        agent: Option<String>,
        /// Deterministic, diff-clean output for version control: the same
        /// unchanged file always exports to the same bytes.
        #[arg(long)]
        git: bool,
        /// `all` includes private records (a stderr line says so); `--git`
        /// never does. Default public and team.
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        /// Write to this file instead of stdout. It's replaced whole (a new
        /// file renamed over it), and owner-only on Unix even if it existed
        /// with a wider mode.
        #[arg(long, short = 'o')]
        output: Option<String>,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Browse the file in a local, read-only web view.
    /// Local browser inspector with 1-click decision confirmation; pass
    /// `--read-only` (or set `MNEMO_INSPECT_READ_ONLY=1`) to disable writes.
    ///
    /// Page load and "Reload" read the file read-only and close it, so a writer
    /// is never blocked; clicking Confirm acquires a single-record write lock
    /// (`confirmed_via=inspect`) behind 5-layer CSRF defense. Serves on
    /// 127.0.0.1 only at a one-time link URL. Press Ctrl-C to stop.
    Inspect {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Port on 127.0.0.1 (default: a random free one).
        #[arg(long)]
        port: Option<u16>,
        /// Open the page in the default browser. The browser gets a
        /// private local page that forwards to the URL (deleted once it has
        /// loaded), not the URL itself. On Linux, a browser installed as a
        /// snap or a flatpak (Ubuntu's default Firefox is a snap) has its
        /// own private /tmp and can't read that page: copy the printed link
        /// instead.
        #[arg(long)]
        open: bool,
        /// Disable 1-click `POST /api/confirm` (strictly read-only inspector;
        /// also enabled automatically when the file is read-only or
        /// `MNEMO_INSPECT_READ_ONLY=1`).
        #[arg(long)]
        read_only: bool,
        /// Stop after this long without a request from the page: `30m`,
        /// `90s`, `1h`, or `0` for never. The server then wipes the secret
        /// and exits.
        #[arg(long, default_value = "30m", value_name = "DURATION")]
        idle_timeout: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Multi-signal ranked retrieval (similarity + recency + importance + frequency).
    ///
    /// Unlike `search`, recall blends four signals, honours type and agent
    /// filters, uses the ANN index if one has been built, and updates the
    /// returned memories' access stats (persisted on the next `flush`).
    Recall {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Query vector as comma-separated floats. Mutually exclusive with
        /// `--query-file` and `--text`. Must match the DB's dimensionality.
        #[arg(long, conflicts_with_all = ["query_file", "text"])]
        query: Option<String>,
        /// Path to a file containing the query vector (`-` for stdin).
        /// Accepts a JSON array, comma-separated floats, or one float
        /// per line. Mutually exclusive with `--query` and `--text`.
        #[arg(long, conflicts_with_all = ["query", "text"])]
        query_file: Option<String>,
        /// Query text to embed via `--embed-cmd` and `--embed-name`. Without
        /// an embedder, a v9 file matches it by keyword instead (keyword-only
        /// recall); a v8 file needs the embedder. Mutually exclusive with
        /// `--query`/`--query-file`.
        #[arg(long, conflicts_with_all = ["query", "query_file"])]
        text: Option<String>,
        /// FMT-9d (v9 files): identifiers or exact terms to match (a version,
        /// a PR number, a function name). Added to vector recall as a BM25
        /// term (hybrid recall); on its own it is keyword-only recall.
        /// `--text` is matched by keyword too, so give this only for
        /// identifiers the text doesn't contain; it replaces the text for the
        /// keyword score.
        #[arg(long)]
        keywords: Option<String>,
        /// Don't match `--text` by keyword (vector-only recall). Same as
        /// `--keywords ""`.
        #[arg(long, conflicts_with = "keywords")]
        no_keywords: bool,
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// Restrict to these memory types (comma-separated:
        /// `episodic,semantic,procedural,working`).
        #[arg(long, value_name = "T[,T...]")]
        r#type: Option<String>,
        /// Restrict to one agent's view (their private memories + shared).
        #[arg(long)]
        agent: Option<String>,
        /// Similarity metric: `cosine` (default), `l2`, or `dot`.
        #[arg(long, default_value = "cosine")]
        metric: String,
        /// Override IVF partitions probed (ignored without an index).
        #[arg(long)]
        n_probe: Option<usize>,
        /// Override candidates reranked exactly (ignored without an index).
        #[arg(long)]
        n_rerank: Option<usize>,
        /// Skip access-tracking (does not bump `accessed_at` /
        /// `access_count`). Opens the file with a shared OS lock so the
        /// command can run alongside a writer holding the exclusive lock.
        #[arg(long)]
        no_track: bool,
        /// Restrict recall to this session_id.
        #[arg(long)]
        session: Option<String>,
        /// Search one thread's saved turns (a past session,
        /// `claude-code:<session id>`): the same as `--filter
        /// _mnemo.thread=<ID> --filter _mnemo.kind=turn`.
        #[arg(long, value_name = "ID")]
        thread: Option<String>,
        /// Repeatable metadata filter, applied before scoring. Shorthand
        /// forms, matched left-to-right:
        ///
        /// * `key=value` — `metadata[key]` equals value
        /// * `key:exists` — `metadata[key]` is present
        /// * `key:in=a,b,c` — `metadata[key]` is one of the comma-split values
        /// * `key:gte=NUM` / `key:lte=NUM` — numeric lower / upper bound
        ///
        /// Values are parsed as JSON when the leading char is one of `[`, `{`,
        /// `"`, `-`, `0..9`, `t`, `f`, or `n` (true / false / null); otherwise
        /// treated as a string. Multiple `--filter`s AND together. For complex
        /// / nested filters, use the Python or MCP APIs.
        #[arg(long = "filter", value_name = "EXPR")]
        filter: Vec<String>,
        /// Cap the total UTF-8 bytes of returned `content` fields. Stops
        /// adding hits once the running sum would exceed this many bytes. The
        /// top-1 hit is always returned, even if it alone is over budget. A
        /// trailing "(truncated: N hits dropped by --max-bytes)" line goes to
        /// stderr whenever the budget cuts something. Roughly 4 bytes per
        /// token for English text.
        #[arg(long)]
        max_bytes: Option<usize>,
        /// Embedder command for `--text` (same contract as
        /// `mnemo remember --embed-cmd`). Ignored when `--query` /
        /// `--query-file` is used.
        #[arg(long, requires = "text")]
        embed_cmd: Option<String>,
        /// Embedder identity for `--text`; must match the manifest.
        #[arg(long, requires = "text")]
        embed_name: Option<String>,
        /// Whether the embedder returns unit-normalized vectors.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The embedder embeds queries differently from documents, under this
        /// convention name (recorded in the file's embedder identity, which
        /// must match). The command then gets each request as
        /// `{"kind":"query"|"document","text":…}` instead of a JSON string.
        #[arg(long, requires = "embed_cmd")]
        embed_query: Option<String>,
        /// Per-request timeout for the embedder (seconds; default 60).
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        /// Restrict recall to explicitly confirmed active `[Fact]` records
        /// only.
        #[arg(long)]
        confirmed: bool,
        #[command(flatten)]
        attach: AttachArgs,
        /// Restrict federated recall to one brain alias (`primary` or an
        /// attached alias), allocating 100% of `--max-bytes` to it.
        #[arg(long, value_name = "ALIAS")]
        brain: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Create a small database and exercise the full lifecycle.
    Demo {
        /// Where to write the demo database.
        #[arg(long, default_value = "demo.mnemo")]
        path: String,
    },
    /// Edit a memory in place. Keeps the ULID, `created_at` and access stats;
    /// any of `--text`, `--importance`, `--metadata`, `--ttl-secs` may change.
    /// `--text` re-embeds through the registered embedder (`--embed-cmd` +
    /// `--embed-name` required). An identical patch is a no-op and prints
    /// `unchanged`.
    Update {
        /// Path to the `.mnemo` file, then the memory's ULID. With one
        /// argument it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// ULID of the memory to update (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// New content text; re-embeds through the built-in embedder, or
        /// the one `--embed-cmd` + `--embed-name` give.
        #[arg(long)]
        text: Option<String>,
        #[command(flatten)]
        fresh: FreshArgs,
        /// New importance in `[0, 1]`.
        #[arg(long)]
        importance: Option<f32>,
        /// Replace user-visible metadata with this JSON object. Reserved
        /// `_mnemo.*` keys on the record are preserved. Pass `{}` to
        /// clear user metadata.
        #[arg(long)]
        metadata: Option<String>,
        /// Set the TTL (seconds). Pass `--clear-ttl` to drop any
        /// existing TTL instead.
        #[arg(long, conflicts_with_all = ["clear_ttl", "expires"])]
        ttl_secs: Option<i64>,
        /// Set the TTL from a duration (`7d`, `24h`, `30m`, `2w`, or whole
        /// seconds).
        #[arg(long, value_name = "DURATION", conflicts_with_all = ["clear_ttl", "ttl_secs"])]
        expires: Option<String>,
        /// Clear any TTL on this memory.
        #[arg(long)]
        clear_ttl: bool,
        /// Embedder command for `--text` (same contract as
        /// `mnemo remember --embed-cmd`).
        #[arg(long, requires = "text")]
        embed_cmd: Option<String>,
        /// Embedder identity for `--text`; must match the manifest.
        #[arg(long, requires = "text")]
        embed_name: Option<String>,
        /// Whether the embedder returns unit-normalized vectors.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The embedder embeds queries differently from documents, under this
        /// convention name (recorded in the file's embedder identity, which
        /// must match). The command then gets each request as
        /// `{"kind":"query"|"document","text":…}` instead of a JSON string.
        #[arg(long, requires = "embed_cmd")]
        embed_query: Option<String>,
        /// Per-request embedder timeout in seconds.
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        #[command(flatten)]
        attach: AttachArgs,
        /// Target brain alias for this update (`primary` or a `:rw` attached
        /// brain; `:ro` attachments are refused and never fall back to
        /// primary).
        #[arg(long, value_name = "ALIAS")]
        brain: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Promote a live `[Unconfirmed]` or `[Hypothesis]` fact record (by ULID
    /// or live key) to a confirmed `[Fact]`, or promote records explicitly
    /// named in a git commit's `Mnemo-Ref:` trailers (`--from-commit <SHA>`).
    Confirm {
        /// Path to the `.mnemo` file, or the target ID/key when omitting PATH
        /// (project brain auto-discovered).
        #[arg(
            default_value = "",
            hide_default_value = true,
            value_name = "PATH_OR_ID"
        )]
        path: String,
        /// ULID or live key of the memory to confirm (when PATH is given).
        #[arg(value_name = "ID_OR_KEY")]
        id_or_key: Option<String>,
        /// Strictly opt-in trailer-based git-commit promotion: promote ONLY
        /// records named in `Mnemo-Ref: <key|id>` commit trailers.
        #[arg(long, value_name = "SHA")]
        from_commit: Option<String>,
        /// Optional artifact ref(s) to attach (repeatable: `file:...`,
        /// `git:...`, `pr:...`, `doc:...`, `url:...`, `ticket:...`).
        #[arg(long = "ref", value_name = "REF")]
        refs: Vec<String>,
        /// Actor confirming the record (`_mnemo.confirmed_by`). Defaults to
        /// `--as` / `MNEMO_AGENT` or `"user"`.
        #[arg(long, value_name = "ACTOR")]
        by: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        #[command(flatten)]
        who: AsArgs,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Strictly read-only decision-lineage query: answers why a file, commit,
    /// PR, doc, ticket, key, or topic is the way it is by walking exact
    /// `--ref` matches, local SHA-256, high-confidence recall (`>= 0.55`),
    /// keyed supersession chains, `--link` edges, related tasks/findings, and
    /// open questions. Emits explicit `[Unknown]` when no confirmed `[Fact]`
    /// matches.
    Why {
        /// Path to the `.mnemo` file, or the target ref/query when omitting PATH
        /// (project brain auto-discovered).
        #[arg(
            default_value = "",
            hide_default_value = true,
            value_name = "PATH_OR_TARGET"
        )]
        path: String,
        /// Artifact ref (`src/auth.rs`, `file:src/auth.rs`, `pr:42`,
        /// `auth-strategy`) or natural-language query (when PATH is given).
        #[arg(value_name = "REF_OR_QUERY")]
        target: Option<String>,
        /// Point-in-time cutoff (`YYYY-MM-DD`, inclusive).
        #[arg(long, value_name = "YYYY-MM-DD", conflicts_with = "between")]
        as_of: Option<String>,
        /// Inclusive date window (`YYYY-MM-DD..YYYY-MM-DD`).
        #[arg(long, value_name = "D1..D2", conflicts_with = "as_of")]
        between: Option<String>,
        /// Byte budget for rendered text output (default: 6144).
        #[arg(long, default_value_t = mnemo_engine::DEFAULT_WHY_BUDGET_BYTES, value_name = "BYTES")]
        budget: usize,
        /// Output format (`text` or `json`).
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        #[command(flatten)]
        attach: AttachArgs,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Strictly read-only, privacy-safe decision brief suitable for PR
    /// descriptions or stakeholder updates. Excludes private records,
    /// unverified SECURITY findings, and raw prompts; redacts secrets and
    /// local home paths.
    Brief {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Read a committed `mnemo export --git` Markdown file (e.g.
        /// `docs/brain.md`) or a `mnemo render --wiki` directory instead of
        /// opening a `.mnemo` brain (no passphrase or keychain needed).
        #[arg(long = "from-export", value_name = "PATH")]
        from_export: Option<std::path::PathBuf>,
        /// Lower bound as `YYYY-MM-DD` or a git revision (`HEAD~5`, `v1.0.0`).
        #[arg(long, value_name = "GIT_REF|YYYY-MM-DD")]
        since: Option<String>,
        /// Filter decisions by `--ref` prefix (e.g. `src/auth` or `file:src/auth`).
        #[arg(long = "ref", value_name = "PREFIX")]
        ref_prefix: Option<String>,
        /// Scope the brief to records matching a changed repository file path
        /// (repeatable).
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<String>,
        /// Read newline-separated changed repository file paths from a file,
        /// or `-` to read from stdin.
        #[arg(long = "changed-files", value_name = "FILE|-")]
        changed_files: Option<String>,
        /// Scope the brief to files changed in a git diff range (e.g.
        /// `origin/main...HEAD`).
        #[arg(long, value_name = "RANGE")]
        diff: Option<String>,
        /// Emit `Mnemo-Ref: <key|id>` commit trailer pointers for PRs.
        #[arg(long)]
        pr: bool,
        /// Byte budget for rendered Markdown output (default: 8192).
        #[arg(long, default_value_t = mnemo_engine::DEFAULT_BRIEF_BUDGET_BYTES, value_name = "BYTES")]
        budget: usize,
        /// Output format (`markdown` or `json`).
        #[arg(long, default_value = "markdown", value_parser = ["markdown", "json"])]
        format: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Atomically commit a JSON batch of facts (with full provenance and
    /// confirmation fields), essence ops, and/or turns in a single WAL flush /
    /// snapshot transaction.
    Commit {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Path to the JSON batch file, or `-` to read JSON from stdin.
        #[arg(long = "from-json", value_name = "FILE|-")]
        from_json: String,
        /// Validate everything (including duplicate-key, epistemic+confirm, and
        /// event_id replay/conflict checks) and print planned outcomes with
        /// zero disk writes.
        #[arg(long)]
        dry_run: bool,
        /// Optional idempotency & lineage event id (overrides JSON `event_id`).
        #[arg(long = "event-id", value_name = "ID")]
        event_id: Option<String>,
        /// Optional human-readable commit message (overrides JSON `commit_message`).
        #[arg(long, short = 'm', value_name = "MSG")]
        message: Option<String>,
        /// Output format (`text` or `json`).
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        /// Unlock with a raw key (32 bytes, or 64 hex digits) instead of a
        /// passphrase.
        #[arg(long, value_name = "PATH", conflicts_with = "passphrase")]
        key_file: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Walk the full chain for a keyed slot, newest first. Entry 0 is the live
    /// record (or empty if the slot is empty); subsequent entries are the
    /// superseded history. Slot resolution matches `mnemo remember --key`:
    /// without `--agent` or `--shared`, walks the default agent's private
    /// slot; pass `--shared` for the shared slot.
    History {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Keyed slot name (passed to `mnemo remember --key` /
        /// `remember_keyed`).
        #[arg(long)]
        key: String,
        /// Query the private slot for this agent. Omit for the default
        /// agent's private slot.
        #[arg(long, conflicts_with = "shared")]
        agent: Option<String>,
        /// Query the shared slot (one per file across every agent)
        /// instead of a private slot. Mutually exclusive with `--agent`.
        #[arg(long, conflicts_with = "agent")]
        shared: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        /// The visibility levels shown: `public`, `team`, `private`, or `all`
        /// (comma-separated; default public and team).
        #[arg(long, value_name = "LEVELS", value_delimiter = ',')]
        visibility: Vec<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Thread archive: ingest a transcript into a thread's archive layer,
    /// export it back, or forget it. The archive is encrypted at rest like any
    /// record; `thread forget` soft-deletes (compact to reclaim space
    /// permanently).
    Thread {
        #[command(subcommand)]
        cmd: ThreadCmd,
    },
    /// Essence (timeline + sections). `render` is the default subcommand.
    /// Section ops take `--section <name>` from {intent, conventions,
    /// decisions, state, open, next, lessons}; timeline entries use `append`.
    Essence {
        #[command(subcommand)]
        cmd: EssenceCmd,
    },
    /// List the restorable snapshots (one per committed flush), or diff two
    /// retained snapshots (`mnemo snapshots diff <TXN_A> <TXN_B>`).
    Snapshots {
        #[command(subcommand)]
        cmd: Option<SnapshotsCmd>,
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Restore the database to a past snapshot (point-in-time recovery).
    Restore {
        /// Path to the `.mnemo` file.
        path: String,
        /// Restore to this transaction id (see `snapshots`).
        #[arg(long, conflicts_with = "to_time")]
        to_txn: Option<u64>,
        /// Restore to the latest snapshot at or before this unix timestamp.
        #[arg(long)]
        to_time: Option<i64>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Set up this project's memory for Claude Code, Cursor, Antigravity,
    /// Codex, VS Code / GitHub Copilot, Devin Desktop / Windsurf, Gemini CLI,
    /// and T3 Code, and print the guide. Safe to run again.
    ///
    /// In a git repository, it finds or creates the project brain
    /// (`.git/mnemo/project.mnemo`) with a generated key kept in the
    /// keychain, installs the built-in model, and wires each detected or
    /// selected client: the MCP server, the hooks that load and save memory
    /// (Claude Code, Cursor, Antigravity's workspace plugin
    /// `.agents/plugins/mnemo/hooks.json`, Codex `.codex/hooks.json`, and
    /// Devin `.devin/hooks.v1.json`), and a skill, rule, or instructions file
    /// with the guide's card. It shows the plan first and asks once; `--yes`
    /// writes without asking, `--print` only shows. With no terminal and no
    /// `--yes` it writes nothing and exits 3. `--undo` removes what it wrote,
    /// never the brain, its key or the model. `--guide` prints only the guide,
    /// which is built into this binary.
    Onboard {
        /// Print only the guide, and touch nothing.
        #[arg(long)]
        guide: bool,
        /// The clients to wire (comma-separated); by default, those found.
        #[arg(long, value_enum, value_delimiter = ',')]
        client: Vec<onboard::Target>,
        /// `local` (this user only; the default) or `project` (committed
        /// files, for a team where everyone runs onboard).
        #[arg(long, value_enum, default_value = "local")]
        scope: onboard::Scope,
        /// The SessionStart hook's most bytes of context (written into its
        /// command as `--budget`; at most 9,000).
        #[arg(long, value_name = "BYTES")]
        hook_budget: Option<usize>,
        /// Write without asking.
        #[arg(long, conflicts_with = "print")]
        yes: bool,
        /// Show the plan, and write nothing.
        #[arg(long)]
        print: bool,
        /// Don't install the built-in model (recall is keyword-only, and the
        /// hooks save nothing, until `mnemo embedder install`).
        #[arg(long)]
        no_model: bool,
        /// Remove what onboard wrote (never the brain, its key or the model).
        #[arg(long)]
        undo: bool,
        /// `stop` writes the Stop continuation (an agent finishing a turn is
        /// kept going for a pre-approved task or a message to it by id; off by
        /// default); `off` removes it. Left out, a re-run keeps what an
        /// earlier one chose.
        #[arg(long, value_enum)]
        wake: Option<onboard::Wake>,
        /// Install the Claude Code plugin instead of writing the hooks and
        /// the skill (from your own terminal: Claude Code ignores `-y` when
        /// an agent runs it).
        #[arg(long)]
        plugin: bool,
        /// Attach your personal brain (`~/.mnemo/personal.mnemo` or
        /// `$MNEMO_PERSONAL_BRAIN`) as `:ro` across local editor configs,
        /// initializing it if absent (unless `--print`). Refused with `--scope
        /// project`.
        #[arg(long, conflicts_with = "without_personal")]
        with_personal: bool,
        /// Implies `--with-personal` and attaches the personal brain as `:rw`
        /// so agents can save durable personal preferences when explicitly
        /// targeting `--brain personal`. Refused with `--scope project`.
        #[arg(long, conflicts_with = "without_personal")]
        personal_rw: bool,
        /// Remove personal brain attach wiring on re-run (bare `mnemo onboard`
        /// re-runs preserve existing attachments).
        #[arg(long, conflicts_with_all = ["with_personal", "personal_rw"])]
        without_personal: bool,
        /// Attach an extra `.mnemo` brain in local editor configs
        /// (`<alias>:<path>[:ro|:rw]`, default `:ro`). Repeatable. Refused
        /// with `--scope project`.
        #[arg(long = "attach", value_name = "SPEC")]
        attach: Vec<String>,
        /// Wire default-on two-tier PreToolUse edit guardrails (on by default
        /// on fresh onboard; bare re-runs keep an earlier choice).
        #[arg(long, conflicts_with = "no_guardrails")]
        guardrails: bool,
        /// Do not wire PreToolUse edit guardrails (or remove them on re-run).
        #[arg(long, conflicts_with = "guardrails")]
        no_guardrails: bool,
        /// Wire/re-enable the SessionStart hook (on by default on fresh
        /// onboard; bare re-runs keep an earlier choice).
        #[arg(long, conflicts_with = "no_start_hook")]
        start_hook: bool,
        /// Omit SessionStart hook wiring across hook-capable editors (zero
        /// preamble bytes added) while preserving MCP server, passive
        /// transcript capture, and PreToolUse edit guardrails.
        #[arg(long, conflicts_with = "start_hook")]
        no_start_hook: bool,
        /// Run Day-1 auto-bootstrap (local git history, repo ADRs, and Claude
        /// auto-memory staged as `[Hypothesis]`) even on an existing brain.
        #[arg(long, conflicts_with = "no_bootstrap")]
        bootstrap: bool,
        /// Skip automatic Day-1 bootstrap on a freshly created project brain.
        #[arg(long, conflicts_with = "bootstrap")]
        no_bootstrap: bool,
        /// Enable deterministic hook auto-staging of user corrections and
        /// dead ends as `[Hypothesis]` (on by default; bare re-runs keep an
        /// earlier choice).
        #[arg(long, conflicts_with = "no_auto_stage")]
        auto_stage: bool,
        /// Disable deterministic hook auto-staging of user corrections and
        /// dead ends (also configurable via `MNEMO_AUTO_STAGE=off`).
        #[arg(long, conflicts_with = "auto_stage")]
        no_auto_stage: bool,
        /// Local path to a dedicated `.mnemo` brain file to create or adopt
        /// and bind to this workspace in `~/.mnemo/workspaces.json` (works in
        /// Git and non-git workspaces; target must be on local non-synced disk).
        #[arg(long, value_name = "PATH", conflicts_with = "undo")]
        brain: Option<std::path::PathBuf>,
        /// The guide's format: `markdown`; `llms-txt`, the site's `llms.txt`
        /// (the card and links, in the llms.txt shape); or `llms-full`, the
        /// site's `llms-full.txt` (the whole guide).
        #[arg(long, value_enum, default_value = "markdown", requires = "guide")]
        format: GuideFormat,
    },
    /// The hooks `mnemo onboard` installs for Claude Code, Cursor,
    /// Antigravity, Codex and Devin Desktop.
    ///
    /// Reads the client's hook JSON on stdin. `session-start` adds the guide's
    /// card, the project's notes and essence, and a short recall to the
    /// agent's context; `pre-compact` and `session-end` save the transcript
    /// into the session's thread, without tool output and with known secret
    /// shapes redacted. It always exits 0, never prompts and never downloads:
    /// a problem is a one-line note.
    Hook {
        /// The event.
        #[arg(value_enum)]
        event: hook::Event,
        /// The client that runs it (its input and output shapes).
        #[arg(long, value_enum)]
        client: hook::Client,
        /// `session-start`'s most bytes of context (default 8,000, at most
        /// 9,000; the card always fits).
        #[arg(long)]
        budget: Option<usize>,
        /// Read-only attached brains (`<alias>:<path>[:ro|:rw]`). Repeatable.
        /// Also reads `MNEMO_ATTACH` (semicolon-delimited; quote `;` in POSIX
        /// shells).
        #[arg(long = "attach", value_name = "SPEC")]
        attach: Vec<String>,
        /// Disable deterministic auto-staging of user corrections and dead ends
        /// during this hook run (also configurable via `MNEMO_AUTO_STAGE=off`).
        #[arg(long)]
        no_auto_stage: bool,
    },
    /// MCP clients: `mcp install` adds this brain's server to one.
    Mcp {
        #[command(subcommand)]
        cmd: McpCmd,
    },
    /// Manage machine-local workspace-to-brain bindings in `~/.mnemo/workspaces.json`.
    Workspaces {
        #[command(subcommand)]
        cmd: WorkspacesCmd,
    },
    /// Relocate the current workspace's `.mnemo` brain file to another local path.
    Brain {
        #[command(subcommand)]
        cmd: BrainCmd,
    },
    /// Serve the `.mnemo` file as a Model Context Protocol server. Reads
    /// JSON-RPC 2.0 requests line-by-line from stdin, writes responses
    /// to stdout, and logs diagnostics to stderr. The secret comes from
    /// the key sources (`MNEMO_PASSPHRASE`, `MNEMO_KEY`, `MNEMO_KEY_FILE`,
    /// `MNEMO_KEY_COMMAND`, or the keychain); there's no flag for it, which
    /// would leak into shell history and process listings, and no prompt.
    /// A relative path is resolved against `CLAUDE_PROJECT_DIR` when Claude
    /// Code sets it, else against the working directory; a missing brain is
    /// an error, never a new one.
    Serve {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Speak the Model Context Protocol (stdio transport). Required
        /// today — the flag exists so future transports (HTTP, SSE, ...)
        /// can co-opt `serve` without breaking scripts.
        #[arg(long)]
        mcp: bool,
        /// Embedder command. When set, the MCP `remember`/`recall`/
        /// `cache_put_semantic`/`cache_get_semantic` tools accept a
        /// `text` param in addition to `vector`; the embedder is
        /// started once at serve start and reused for every call.
        /// Same contract as `mnemo remember --embed-cmd`.
        #[arg(long, requires = "embed_name")]
        embed_cmd: Option<String>,
        /// Embedder identity (recorded on the scaffold manifest).
        #[arg(long, requires = "embed_cmd")]
        embed_name: Option<String>,
        /// Whether the embedder returns unit-normalized vectors.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The embedder embeds queries differently from documents, under this
        /// convention name (recorded in the file's embedder identity, which
        /// must match). The command then gets each request as
        /// `{"kind":"query"|"document","text":…}` instead of a JSON string.
        #[arg(long, requires = "embed_cmd")]
        embed_query: Option<String>,
        /// Per-request timeout for the embedder (seconds; default 60).
        /// Prevents a stuck child from freezing the MCP agent.
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        /// Shared mode (the default): hold no lock between tool calls, so
        /// other servers, the CLI and Python can use the file meanwhile; each
        /// tool call takes the lock for itself, waiting up to `--wait`. The
        /// flag is kept so configs that name it keep working.
        #[arg(long)]
        shared: bool,
        /// Hold the file's lock for the server's whole life: a second server
        /// or a CLI write on the same file gets `Locked`.
        #[arg(long, conflicts_with = "shared")]
        exclusive: bool,
        /// In shared mode: use it on a network or synced folder anyway,
        /// where the lock may not reach every process.
        #[arg(long, conflicts_with = "exclusive")]
        allow_network_fs: bool,
        #[command(flatten)]
        attach: AttachArgs,
    },
    /// The built-in embedder (snowflake-arctic-embed-xs on candle). Its model
    /// is fetched once into the cache directory, on first use or with `mnemo
    /// embedder install`.
    Embedder {
        #[command(subcommand)]
        cmd: EmbedderCmd,
    },
    /// Result-cache management. One `.mnemo` file is both an agent-memory
    /// store AND a durable key/value cache; these commands manipulate the
    /// cache side.
    Cache {
        #[command(subcommand)]
        op: CacheOp,
    },
}

/// `mnemo wake`.
#[derive(Subcommand)]
enum WakeCmd {
    /// Pause wake-ups for every session of this brain.
    Pause,
    /// Resume them.
    Resume,
    /// Whether they're paused, whether `MNEMO_WAKE` turns them off here, and
    /// the `crossSessionInbound` settings found.
    Status,
}

/// 13a: the `crossSessionInbound` values in Claude Code's settings files
/// (the user's and this project's), as `(file, value)`.
fn cross_session_inbound(dir: &std::path::Path) -> Vec<(String, String)> {
    fn find(v: &serde_json::Value) -> Option<String> {
        match v {
            serde_json::Value::Object(o) => o
                .get("crossSessionInbound")
                .and_then(|x| x.as_str().map(str::to_string))
                .or_else(|| o.values().find_map(find)),
            _ => None,
        }
    }
    let mut files = Vec::new();
    if let Some(h) = std::env::var_os("HOME") {
        files.push(std::path::PathBuf::from(h).join(".claude/settings.json"));
    }
    files.push(dir.join(".claude/settings.json"));
    files.push(dir.join(".claude/settings.local.json"));
    files
        .into_iter()
        .filter_map(|f| {
            let text = std::fs::read_to_string(&f).ok()?;
            let v: serde_json::Value = serde_json::from_str(&text).ok()?;
            Some((f.display().to_string(), find(&v)?))
        })
        .collect()
}

/// `mnemo task`.
#[derive(Subcommand)]
enum TaskCmd {
    /// Queue a task. Prints its slug and whether it was added, updated
    /// (the slug existed) or unchanged.
    Add {
        /// One line.
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        /// The role that may take it (default: any).
        #[arg(long = "for", value_name = "ROLE")]
        for_role: Option<String>,
        /// Slugs it waits for (comma-separated).
        #[arg(long, value_delimiter = ',')]
        after: Vec<String>,
        /// Its owner may set `done` without you.
        #[arg(long)]
        pre_approved: bool,
        /// Its name (else made from the title).
        #[arg(long)]
        slug: Option<String>,
        /// What it's about: a finding's id (`AUD-001.1`), a file, a PR
        /// (repeatable). `export --git` leaves out a task that refs a SECURITY
        /// finding until that finding is verified.
        #[arg(long = "ref", value_name = "REF")]
        refs: Vec<String>,
    },
    /// Take the next task for your role (`--role`, else `MNEMO_ROLE`).
    /// Prints its slug, the claim token, the expiry and the title; exits 1
    /// when there's nothing to take.
    Next,
    /// Take the task a pointer names, as `next` takes one: the same claim,
    /// printed the same way. For your role (`--role`, else `MNEMO_ROLE`).
    /// Refused, exit 1, when its `after` tasks aren't done (it names them),
    /// when it's ready or done, and when another agent's claim on it is live.
    Take { slug: String },
    /// Move your task along (`--status ready|blocked|queued|active|done`)
    /// or add a `--note`. Exits 1 with `lost` when another agent took it
    /// back. As its creator, `--after <slug>[,<slug>]` changes what it
    /// waits for (`--after ""`: nothing), refusing a cycle.
    Update {
        slug: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        note: Option<String>,
        /// The claim token `next` printed, for the strict check.
        #[arg(long)]
        token: Option<String>,
        /// The slugs it waits for now (comma-separated), replacing its
        /// `after`; its creator's. Goes alone, without `--status`, `--note` or
        /// `--token`.
        #[arg(long, value_delimiter = ',', conflicts_with_all = ["status", "note", "token"])]
        after: Option<Vec<String>>,
    },
    /// The tasks, oldest first.
    List {
        #[arg(long)]
        status: Option<String>,
        /// Only those this role may take.
        #[arg(long = "for", value_name = "ROLE")]
        for_role: Option<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// One task, with its history.
    Get {
        slug: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
}

/// `mnemo finding`.
#[derive(Subcommand)]
enum FindingCmd {
    /// Add a finding, `open`, under an id you give (`AUD-001.1`). Prints its
    /// id and status.
    Add {
        /// Capital letters, `-`, a number, `.`, a number (`AUD-001.1`).
        id: String,
        /// SECURITY, CORRECTNESS, PERF, PLAN-REFINEMENT, PRODUCT or DX/DOCS.
        #[arg(long)]
        category: String,
        /// HIGH, MEDIUM, LOW or IDEA.
        #[arg(long)]
        priority: String,
        /// One line.
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        body: String,
        /// What it points at (repeatable): a file and line, a commit, a PR.
        #[arg(long = "ref", value_name = "REF")]
        refs: Vec<String>,
    },
    /// Triage a finding: `--status accepted|deferred|rejected|needs-user`,
    /// with `--text` (why).
    Triage {
        id: String,
        #[arg(long)]
        status: String,
        #[arg(long)]
        text: String,
    },
    /// Verify a finding against `--ref` (a commit, a tag, a PR). A `SECURITY`
    /// finding takes only a published release tag (`v1.0.0`).
    Verify {
        id: String,
        #[arg(long = "ref", value_name = "REF")]
        verified_ref: String,
    },
    /// The findings, ordered by id.
    List {
        #[arg(long)]
        status: Option<String>,
        /// Its id's prefix (`AUD-001`).
        #[arg(long)]
        batch: Option<String>,
        #[arg(long)]
        category: Option<String>,
        #[arg(long)]
        priority: Option<String>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
    /// One finding, with its history.
    Get {
        id: String,
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
}

/// v0.18.0: a finding as JSON (the CLI's `--format json|jsonl`, and the
/// MCP tool's shape).
fn finding_json(f: &mnemo_engine::Finding) -> serde_json::Value {
    serde_json::json!({
        "id": f.id, "record_id": f.record_id.to_string(), "batch": f.batch, "category": f.category, "priority": f.priority,
        "title": f.title, "body": f.body, "refs": f.refs, "author": f.author,
        "status": f.status, "triage": f.triage, "triaged_by": f.triaged_by,
        "verified_ref": f.verified_ref, "verified_by": f.verified_by,
        "created_at": f.created_at, "history": f.history,
    })
}

/// The token `claim take` printed, after the topic or as `--token` (the
/// positional form also works).
#[derive(clap::Args, Debug)]
struct ClaimToken {
    /// The token `claim take` printed.
    #[arg(
        value_name = "TOKEN",
        required_unless_present = "token_flag",
        conflicts_with = "token_flag"
    )]
    token: Option<String>,
    /// The same token, as a flag.
    #[arg(long = "token", id = "token_flag", value_name = "TOKEN")]
    token_flag: Option<String>,
}

impl ClaimToken {
    /// One of the two is always there: clap requires one and refuses both.
    fn get(&self) -> &str {
        self.token
            .as_deref()
            .or(self.token_flag.as_deref())
            .unwrap_or_default()
    }
}

/// `mnemo claim`.
#[derive(Subcommand)]
enum ClaimCmd {
    /// Claim a topic for `--ttl` (default 15m; 30s to 24h). Prints
    /// `claimed`, the token and the expiry.
    Take {
        /// What you claim (one line).
        topic: String,
        /// The lease: seconds, or `90s`, `15m`, `2h`.
        #[arg(long)]
        ttl: Option<String>,
    },
    /// Renew your claim from now, for `--ttl` or its lease.
    Renew {
        topic: String,
        #[command(flatten)]
        token: ClaimToken,
        #[arg(long)]
        ttl: Option<String>,
    },
    /// Release your claim.
    Release {
        topic: String,
        #[command(flatten)]
        token: ClaimToken,
    },
    /// Whether your token still holds the topic (exit 1 when it's lost).
    Check {
        topic: String,
        #[command(flatten)]
        token: ClaimToken,
    },
    /// The agents: role, tool, last active, whether their process is alive
    /// (`unknown` without a long-lived one), and what they hold.
    Who {
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
    },
}

/// Subcommands under `mnemo thread`.
#[derive(Subcommand)]
enum EmbedderCmd {
    /// Download the built-in embedder's model (91.0 MB) into the cache
    /// directory, checking each file's SHA-256. Prints the size first, and
    /// fetches nothing when the model is already there.
    Install,
    /// Show the built-in embedder's model, its identity, and whether it's
    /// installed (or, with `--model-dir`, what that directory holds).
    Status,
}

/// `thread ingest --tool-results`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ToolResultsArg {
    /// Keep each tool result's body.
    Full,
    /// Keep only `[tool_result ok|error, N bytes]`.
    Omit,
}

impl From<ToolResultsArg> for mnemo_engine::ToolResults {
    fn from(t: ToolResultsArg) -> Self {
        match t {
            ToolResultsArg::Full => mnemo_engine::ToolResults::Full,
            ToolResultsArg::Omit => mnemo_engine::ToolResults::Omit,
        }
    }
}

/// `onboard --guide`'s formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum GuideFormat {
    /// The guide as Markdown.
    Markdown,
    /// The guide's card and links in the llms.txt shape
    /// (<https://llmstxt.org/>), as the site's `llms.txt`.
    LlmsTxt,
    /// The whole guide, as the site's `llms-full.txt`.
    LlmsFull,
    /// The Claude Code plugin's skill
    /// (`integrations/claude-code/skills/mnemo/SKILL.md`).
    #[value(hide = true)]
    PluginSkill,
}

#[derive(Subcommand)]
enum WorkspacesCmd {
    /// List all workspace-to-brain bindings in `~/.mnemo/workspaces.json`.
    List {
        /// Output as JSON array.
        #[arg(long)]
        json: bool,
    },
    /// Remove a workspace binding from `~/.mnemo/workspaces.json` without deleting the brain file.
    Unbind {
        /// Workspace root path to unbind (defaults to the current workspace).
        #[arg(value_name = "WORKSPACE")]
        workspace: Option<std::path::PathBuf>,
    },
    /// Remove stale entries whose workspace or brain file no longer exists on disk.
    Prune {
        /// Preview entries that would be removed without modifying `~/.mnemo/workspaces.json`.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum BrainCmd {
    /// Move the current workspace's brain to a local destination path and update `~/.mnemo/workspaces.json`.
    Move {
        /// Destination local `.mnemo` file path (must not already exist or reside in a cloud-synced folder).
        #[arg(value_name = "DEST")]
        dest: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Add this brain's MCP server to a client's config.
    ///
    /// It writes `serve --mcp --shared <file>`, never a secret. In a project
    /// scope (a file that's committed) it writes `mnemo` from the PATH and a
    /// path relative to the project root, never an absolute path or a command.
    /// It shows a diff first (environment values masked) and asks, unless
    /// `--yes`; `--print` shows it and writes nothing. Clients: claude-code
    /// (through `claude mcp add-json` when `claude` is on the PATH, else
    /// `.mcp.json`), cursor, claude-desktop, codex, vscode (alias copilot),
    /// devin (alias windsurf), gemini-cli, t3code (aliases t3, t3-code).
    Install {
        /// The client.
        #[arg(long, value_enum)]
        client: mcp_install::Client,
        /// Where: `project` (the default inside a git work tree), `local`
        /// (per-user project config) or `user` (the default elsewhere).
        #[arg(long, value_enum)]
        scope: Option<mcp_install::Scope>,
        /// The server's name in the client.
        #[arg(long, default_value = "mnemo")]
        name: String,
        /// Show what would be written, and write nothing.
        #[arg(long)]
        print: bool,
        /// Write without asking.
        #[arg(long, conflicts_with = "print")]
        yes: bool,
        /// Attach an extra `.mnemo` brain in local/user MCP configs
        /// (`<alias>:<path>[:ro|:rw]`, default `:ro`). Repeatable. Refused
        /// with `--scope project`.
        #[arg(long = "attach", value_name = "SPEC")]
        attach: Vec<String>,
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
    },
}

#[derive(Subcommand)]
enum ThreadCmd {
    /// Ingest a transcript file into a thread's archive. Idempotent
    /// by per-turn `turn_id`: running it again on a longer transcript
    /// appends only the new turns. It batch-embeds every turn, with the
    /// built-in embedder or `--embed-cmd` + `--embed-name`.
    Ingest {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Thread id to append under. New if no prior ingest used it.
        #[arg(long)]
        thread: String,
        /// Transcript file (one JSON object per line). `-` reads stdin.
        #[arg(long)]
        transcript: String,
        /// Transcript format: `jsonl` (the generic shape),
        /// `claude-code-jsonl` (`~/.claude/projects/<p>/<s>.jsonl`), or
        /// `antigravity-jsonl` (Antigravity `transcript.jsonl`).
        #[arg(long, default_value = "jsonl")]
        format: String,
        /// What a `claude-code-jsonl` transcript's tool results keep: `full`
        /// (the body) or `omit` (a `[tool_result ok|error, N bytes]` marker).
        /// The hooks use `omit`.
        #[arg(long, value_enum, default_value = "full")]
        tool_results: ToolResultsArg,
        /// Replace known secret shapes (private keys, cloud and API tokens,
        /// JWTs, recovery codes, secret-looking `NAME=value`s) with
        /// `[redacted: <kind>]` before storing. A best effort. The hooks
        /// always use it.
        #[arg(long)]
        redact: bool,
        /// Embedder command (same contract as `mnemo remember --embed-cmd`),
        /// in place of the built-in embedder.
        #[arg(long, requires = "embed_name")]
        embed_cmd: Option<String>,
        /// Embedder identity recorded on the scaffold manifest (with
        /// `--embed-cmd`).
        #[arg(long, requires = "embed_cmd")]
        embed_name: Option<String>,
        /// Whether the embedder returns unit-normalized vectors.
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        embed_normalize: bool,
        /// The embedder embeds queries differently from documents, under this
        /// convention name (recorded in the file's embedder identity, which
        /// must match). The command then gets each request as
        /// `{"kind":"query"|"document","text":…}` instead of a JSON string.
        #[arg(long)]
        embed_query: Option<String>,
        /// Per-request embedder timeout in seconds.
        #[arg(long, default_value_t = 60)]
        embed_timeout: u64,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Export a thread's archive back to a JSON-lines transcript. The
    /// output shape matches the generic `--format jsonl` input, so a
    /// round trip (ingest → export) is byte-equal for turns that
    /// weren't truncated or chunked.
    Export {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Thread id to export.
        #[arg(long)]
        thread: String,
        /// Output file. Default: stdout.
        #[arg(long, short = 'o')]
        output: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Soft-delete every record in a thread's archive. Compact later
    /// to reclaim space permanently.
    Forget {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Thread id to forget.
        #[arg(long)]
        thread: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Start a new thread that continues from a previous one. Writes a link
    /// record (`_mnemo.continues`); `mnemo essence --thread <new>` then pulls
    /// the prior thread's open items, `next` and last-N timeline entries ahead
    /// of its own essence.
    Start {
        /// Path to the `.mnemo` file, then the new thread id. With one
        /// argument it's the thread id, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// New thread id (when PATH is given).
        #[arg(value_name = "NEW")]
        new: Option<String>,
        /// Previous thread id to continue from.
        #[arg(long)]
        from: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// List archived threads newest-first with timestamps, turn counts,
    /// real-turn counts, and essence preview.
    List {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Maximum number of threads to show.
        #[arg(long)]
        limit: Option<usize>,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Lexical search over non-marker archived turns returning compact
    /// snippets + `(thread_id, turn_seq)`. Keeps the main fact BM25 index
    /// completely untouched.
    Search {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Query text / keywords to search across non-marker turns.
        #[arg(long, alias = "text")]
        query: String,
        /// Restrict search to one thread id.
        #[arg(long)]
        thread: Option<String>,
        /// Maximum hits to return (default 10).
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        /// Byte budget across returned snippets (default 6144; 0 = unbounded).
        #[arg(long, default_value_t = 6144)]
        max_bytes: usize,
        /// Number of immediately preceding same-thread non-marker turns to
        /// include as sanitized <=200 B context snippets (0..=3, default 0).
        #[arg(long, default_value_t = 0)]
        context: usize,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Ranged, byte-budgeted read of a thread's turns in `_mnemo.seq` order.
    Read {
        /// Path to the `.mnemo` file. Leave it out for this project's brain.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Thread id to read.
        #[arg(long)]
        thread: String,
        /// First `_mnemo.seq` to include (inclusive).
        #[arg(long)]
        from_seq: Option<u64>,
        /// Last `_mnemo.seq` to include (inclusive).
        #[arg(long)]
        to_seq: Option<u64>,
        /// Byte budget for returned turns (default 8192).
        #[arg(long, default_value_t = 8192)]
        max_bytes: usize,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// Subcommands under `mnemo snapshots`.
#[derive(Subcommand)]
enum SnapshotsCmd {
    /// Privacy-safe diff between two retained snapshots (`<TXN_A>` ->
    /// `<TXN_B>`). Strictly read-only; omits private record bodies unless
    /// `--include-private` is passed.
    Diff {
        /// Path to the `.mnemo` file (when 3 args are given), else `<TXN_A>`.
        #[arg(value_name = "PATH_OR_TXN_A")]
        path: String,
        /// `<TXN_A>` (when PATH is given), else `<TXN_B>`.
        #[arg(value_name = "TXN_A")]
        txn_a: String,
        /// `<TXN_B>` (when PATH is given).
        #[arg(value_name = "TXN_B")]
        txn_b: Option<String>,
        /// Include private record bodies and snippets (omitted by default).
        #[arg(long)]
        include_private: bool,
        /// Output format (`text`/`table`, `json`, or `jsonl`).
        #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
        format: OutputFormat,
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// Subcommands under `mnemo essence`.
#[derive(Subcommand)]
enum EssenceCmd {
    /// Render the deterministic markdown view of a thread's essence
    /// (or the project layer with `--project`). Prints to stdout.
    Render {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Thread id. Omit with `--project` for the project layer.
        #[arg(long, conflicts_with = "project")]
        thread: Option<String>,
        /// Render the project layer instead of a thread.
        #[arg(long, conflicts_with = "thread")]
        project: bool,
        /// Byte budget for the render (default 6144).
        #[arg(long, default_value_t = 6144)]
        budget: usize,
        /// Put each item's id after its status, for `essence
        /// update|resolve|remove`.
        #[arg(long)]
        ids: bool,
        /// Show resolved items inline instead of folding them into `- +N
        /// resolved (essence render --all)`.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Add a new section item (intent/conventions/decisions/state/
    /// open/next/lessons). Status starts at `open`.
    Add {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Section name.
        #[arg(long)]
        section: String,
        /// Item text (≤ 280 bytes).
        #[arg(long)]
        text: String,
        /// Thread id. Omit with `--project` for the project layer.
        #[arg(long, conflicts_with = "project")]
        thread: Option<String>,
        /// Project-scoped item (every thread's render shows it).
        #[arg(long, conflicts_with = "thread")]
        project: bool,
        /// Optional refs: comma-separated turn ids, memory ids, commits, paths.
        #[arg(long)]
        refs: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Append a new timeline entry (append-only, ≤ 600 bytes).
    Append {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// `<git-common-dir>/mnemo/project.mnemo`, found from `-C`, else
        /// `CLAUDE_PROJECT_DIR`, else the working directory.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Entry text (≤ 600 bytes).
        #[arg(long)]
        text: String,
        /// Thread id. Omit with `--project` for the project-level
        /// timeline (rare — most milestones belong to a thread).
        #[arg(long, conflicts_with = "project")]
        thread: Option<String>,
        #[arg(long, conflicts_with = "thread")]
        project: bool,
        #[arg(long)]
        refs: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Update an existing section item's text in place.
    Update {
        /// Path to the `.mnemo` file, then the item's ULID. With one argument
        /// it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// ULID of the section item to update (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// New text (≤ 280 bytes).
        #[arg(long)]
        text: String,
        /// Optional replacement refs.
        #[arg(long)]
        refs: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Mark a section item resolved (`open → resolved`).
    Resolve {
        /// Path to the `.mnemo` file, then the item's ULID. With one argument
        /// it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// ULID of the section item to resolve (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Soft-delete a section item. Compact to reclaim space.
    Remove {
        /// Path to the `.mnemo` file, then the item's ULID. With one argument
        /// it's the ULID, and the brain is this project's.
        #[arg(value_name = "PATH")]
        path: String,
        /// ULID of the section item to remove (when PATH is given).
        #[arg(value_name = "ID")]
        id: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// Subcommands under `mnemo cache`. Each operates on a `--ns` namespace
/// inside the given `.mnemo` file. Passphrase resolves via `--passphrase`
/// or `MNEMO_PASSPHRASE` (same rules as top-level commands).
#[derive(Subcommand)]
enum CacheOp {
    /// Look up a key; prints the value to stdout on hit, non-zero
    /// exit on miss.
    Get {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// as with `get`.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        /// Cache namespace.
        #[arg(long)]
        ns: String,
        /// Cache key (SHA-256 hashed by the engine).
        #[arg(long)]
        key: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Insert or overwrite an entry. Either `--value <string>` (UTF-8)
    /// or `--file <path>` (raw bytes) must be provided.
    Put {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// as with `get`.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        key: String,
        /// Inline UTF-8 value. Mutually exclusive with `--file`.
        #[arg(long, conflicts_with = "file")]
        value: Option<String>,
        /// Path to a file whose bytes become the value. Mutually
        /// exclusive with `--value`.
        #[arg(long, conflicts_with = "value")]
        file: Option<String>,
        /// Free-form content-type label recorded on the entry.
        #[arg(long, default_value = "text")]
        content_type: String,
        /// TTL in seconds. Omit for no expiry.
        #[arg(long)]
        ttl: Option<u64>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Tombstone an entry. Space reclaimed by `mnemo compact`.
    Delete {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// as with `get`.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long)]
        ns: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Print cache statistics as JSON. `--ns` restricts to one
    /// namespace; without it the whole cache is summarized.
    Stats {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// as with `get`.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long)]
        ns: Option<String>,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// Tombstone entries in bulk. `--ns` restricts to one namespace.
    /// `--expired` restricts to TTL-expired entries only; otherwise
    /// every live entry in the scope is tombstoned.
    Purge {
        /// Path to the `.mnemo` file. Leave it out for this project's brain,
        /// as with `get`.
        #[arg(default_value = "", hide_default_value = true)]
        path: String,
        #[arg(long)]
        ns: Option<String>,
        #[arg(long)]
        expired: bool,
        #[arg(long)]
        passphrase: Option<String>,
    },
}

/// Resolve the passphrase from (in priority order) the `--passphrase` flag,
/// the `MNEMO_PASSPHRASE` env var, or an interactive TTY prompt without
/// echo. Non-interactive paths (env var, `--passphrase`) keep working so
/// scripts and CI don't break.
///
/// When `--passphrase` is used the passphrase ends up in shell history and
/// process listings; we warn once to stderr to make that obvious.
/// FMT-9f: the hint `info` and `about` print for a v8 file.
/// TOK-1: what to say about a keyword index that isn't tokenizer 2.
fn tokenizer_note(path: &str, k: mnemo_engine::KeywordTokenizer) -> Option<String> {
    match k {
        mnemo_engine::KeywordTokenizer::V2 => None,
        mnemo_engine::KeywordTokenizer::V1 => Some(format!(
            "keywords match whole words as written; `mnemo compact {path}` rebuilds the \
             index so parts of dotted names and possessives match too"
        )),
        mnemo_engine::KeywordTokenizer::Mixed => Some(format!(
            "a build before v0.15 wrote to the keyword index, so parts of words match only \
             some memories; `mnemo compact {path}` rebuilds it"
        )),
    }
}

fn upgrade_hint(path: &str, format_version: u16) -> Option<String> {
    (format_version < 9).then(|| {
        format!(
            "v{format_version} file: run `mnemo compact {path}` to upgrade to v9 \
             (upgrade every tool that reads it first)"
        )
    })
}

fn passphrase(arg: &Option<String>) -> std::result::Result<String, String> {
    if let Some(p) = arg {
        eprintln!(
            "warning: passing the passphrase as `--passphrase` is insecure; \
             it lands in shell history and process listings. Prefer the \
             MNEMO_PASSPHRASE env var, or omit both to be prompted."
        );
        return Ok(p.clone());
    }
    if let Ok(p) = std::env::var("MNEMO_PASSPHRASE") {
        return Ok(p);
    }
    // No flag, no env var. If stdin is a TTY, prompt without echo. If it
    // isn't (e.g. a CI runner without a real terminal), bail with the
    // historical error message so existing scripts that forgot to set
    // MNEMO_PASSPHRASE get the same diagnostic they used to.
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return Err("no passphrase: pass --passphrase or set MNEMO_PASSPHRASE".to_string());
    }
    rpassword::prompt_password("Passphrase: ")
        .map_err(|e| format!("failed to read passphrase: {e}"))
}

/// How long a command waits for the brain's lock (`--wait`, default 10 s).
static WAIT: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();

/// 12.4: the lock layer's options for this command: `--wait` as the
/// deadline.
fn wait_opts() -> mnemo_engine::SharedOptions {
    let mut o = mnemo_engine::SharedOptions::default();
    if let Some(w) = WAIT.get() {
        o.deadline = *w;
    }
    o
}

/// `--wait`'s value: `10s`, `500ms`, `2m`, or a bare number of seconds.
fn parse_wait(s: &str) -> std::result::Result<std::time::Duration, String> {
    let s = s.trim();
    let (num, unit) = match s.find(|c: char| c.is_ascii_alphabetic()) {
        Some(i) => s.split_at(i),
        None => (s, "s"),
    };
    let n: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("not a duration: {s:?} (try 10s, 500ms or 2m)"))?;
    let secs = match unit.trim() {
        "ms" => n / 1000.0,
        "s" => n,
        "m" => n * 60.0,
        other => return Err(format!("unknown unit {other:?} in {s:?} (use ms, s or m)")),
    };
    if !secs.is_finite() || secs < 0.0 {
        return Err(format!("not a duration: {s:?}"));
    }
    Ok(std::time::Duration::from_secs_f64(secs.min(1e9)))
}

/// 12.4: a read-only open through the lock layer: it waits up to `--wait`
/// for a writer instead of failing at once, and runs alongside other
/// readers.
fn open_r(path: &str, s: &inspect::Secret) -> mnemo_engine::Result<Mnemo> {
    open_ro(path, s)
}

/// 12.4: a read-write open through the lock layer, for one command's
/// write: it waits up to `--wait` with writer preference, and names `op`
/// to a shared caller that times out meanwhile.
fn open_w(path: &str, s: &inspect::Secret, op: &str) -> mnemo_engine::Result<Mnemo> {
    open_rw(path, s, op)
}

/// A started embedder and the vectors it made.
type Embedded = (Box<dyn mnemo_engine::Embedder>, Vec<Vec<f32>>);

/// 12.4 (slow work first, unlocked): start the embedder and embed `texts`
/// before the brain's lock is taken, so a slow embedder (or the built-in's
/// first download) never keeps other sessions waiting. The identity's width
/// comes from the file's header (no key, no lock); when that can't be read
/// (a torn header), `None`, and the caller embeds after its write open, as
/// before.
fn embed_first(
    path: &str,
    cmd: Option<&str>,
    name: Option<&str>,
    normalize: bool,
    timeout: u64,
    query: &str,
    texts: &[&str],
) -> std::result::Result<Option<Embedded>, String> {
    let Ok(dimensions) = Mnemo::peek_dimensions(path) else {
        return Ok(None);
    };
    let embedder = new_embedder(cmd, name, normalize, timeout, query, Some(dimensions))?;
    let vectors = embedder.embed(texts).map_err(fmt)?;
    Ok(Some((embedder, vectors)))
}

/// 12.3 step 5: the global `--model-dir`.
static MODEL_DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// The embedder a command uses: the `--embed-cmd` protocol when it's given
/// (with `--embed-name`), otherwise the built-in embedder (12.3 step 5).
/// `dimensions` is the file's width: an `--embed-cmd` identity takes it, and
/// the built-in, whose width is its own, is checked against it. `None`
/// (`reembed` to the built-in) skips that check.
fn new_embedder(
    cmd: Option<&str>,
    name: Option<&str>,
    normalize: bool,
    timeout: u64,
    query: &str,
    dimensions: Option<usize>,
) -> std::result::Result<Box<dyn mnemo_engine::Embedder>, String> {
    let Some(cmd) = cmd else {
        if name.is_some() {
            return Err("--embed-name needs --embed-cmd".into());
        }
        let builtin = builtin_embedder()?;
        if let Some(d) = dimensions {
            let width = builtin.identity().dimensions;
            if d != width {
                return Err(format!(
                    "this file is {d}-dimensional and the built-in embedder is {width}: pass \
                     the file's own embedder (--embed-cmd and --embed-name), or move the file \
                     to the built-in with `mnemo reembed <file> --embed-dims {width}`"
                ));
            }
        }
        return Ok(builtin);
    };
    let name = name.ok_or_else(|| "--embed-cmd needs --embed-name".to_string())?;
    let identity = mnemo_engine::EmbedderIdentity {
        name: name.to_string(),
        dimensions: dimensions.unwrap_or_default(),
        normalize,
        query_convention: query.to_string(),
    };
    Ok(Box::new(
        mnemo_engine::EmbedCmd::new(cmd, identity)
            .map_err(fmt)?
            .with_timeout(std::time::Duration::from_secs(timeout)),
    ))
}

/// 12.3 step 5: the built-in embedder, from `--model-dir`, or from the cache
/// (downloaded on first use, with the size said on stderr first).
#[cfg(feature = "embed-candle")]
fn builtin_embedder() -> std::result::Result<Box<dyn mnemo_engine::Embedder>, String> {
    let e = match MODEL_DIR.get().and_then(Option::as_deref) {
        Some(dir) => mnemo_engine::BuiltinEmbedder::from_dir(dir),
        None => mnemo_engine::BuiltinEmbedder::load_or_install(&mut |m| eprintln!("{m}")),
    }
    .map_err(fmt)?;
    Ok(Box::new(e))
}

/// Without `embed-candle` there's no built-in embedder.
#[cfg(not(feature = "embed-candle"))]
fn builtin_embedder() -> std::result::Result<Box<dyn mnemo_engine::Embedder>, String> {
    Err("this build of mnemo has no built-in embedder: pass --embed-cmd and --embed-name".into())
}

/// 12.3 step 5: `mnemo embedder install` and `mnemo embedder status`.
#[cfg(feature = "embed-candle")]
fn run_embedder(cmd: EmbedderCmd) -> std::result::Result<(), String> {
    use mnemo_engine::builtin;
    use mnemo_engine::Embedder;
    let dir = builtin::model_dir().map_err(fmt)?;
    let size = builtin::human_size(builtin::download_size());
    match cmd {
        EmbedderCmd::Install => {
            if MODEL_DIR.get().is_some_and(Option::is_some) {
                return Err(
                    "--model-dir loads a model of your own; there's nothing to install".into(),
                );
            }
            println!(
                "the built-in embedder: {}@{} ({size}), into {}",
                builtin::MODEL,
                builtin::REVISION,
                dir.display()
            );
            // `install` hashes the files there and replaces any that don't
            // match (RB-010.4 item 2).
            let mut fetched = false;
            builtin::install(&mut |m| {
                fetched = true;
                eprintln!("{m}")
            })
            .map_err(fmt)?;
            builtin::BuiltinEmbedder::load().map_err(fmt)?;
            println!(
                "{}",
                if fetched {
                    "installed"
                } else {
                    "already installed"
                }
            );
        }
        EmbedderCmd::Status => {
            println!("model:      {}", builtin::MODEL);
            println!("revision:   {}", builtin::REVISION);
            match MODEL_DIR.get().and_then(Option::as_deref) {
                Some(d) => {
                    let e = builtin::BuiltinEmbedder::from_dir(d).map_err(fmt)?;
                    println!("model dir:  {} (--model-dir)", d.display());
                    println!(
                        "files:      {}",
                        if e.is_builtin() {
                            "the pinned files (the built-in embedder)"
                        } else {
                            "not the pinned files (an identity of their own)"
                        }
                    );
                    println!("identity:   {}", e.identity().name);
                }
                None => {
                    println!("identity:   {}", builtin::identity().name);
                    println!("cache:      {}", dir.display());
                    // The hashes, not just the sizes (RB-010.4 item 1).
                    println!(
                        "installed:  {}",
                        if !builtin::is_installed() {
                            format!(
                                "no ({size} to fetch on first use, or `mnemo embedder install`)"
                            )
                        } else {
                            match builtin::verify_installed() {
                                Ok(()) => "yes (every file matches its pinned SHA-256)".into(),
                                Err(mnemo_engine::MnemoError::Invalid(why)) => {
                                    format!("no ({why})")
                                }
                                Err(e) => format!("no ({e})"),
                            }
                        }
                    );
                }
            }
        }
    }
    Ok(())
}

/// Without `embed-candle` there's no built-in embedder.
#[cfg(not(feature = "embed-candle"))]
fn run_embedder(_: EmbedderCmd) -> std::result::Result<(), String> {
    Err("this build of mnemo has no built-in embedder (pass --embed-cmd and --embed-name)".into())
}

/// 12.3 step 5: `serve --mcp` with no `--embed-cmd` serves with the
/// built-in embedder, in a build that has it.
fn serve_builtin(
    p: &std::path::Path,
    shared: Option<mnemo_engine::SharedOptions>,
    attaches: Vec<mnemo_engine::AttachSpec>,
) -> mnemo_engine::Result<()> {
    #[cfg(feature = "embed-candle")]
    {
        let dir = MODEL_DIR.get().and_then(Option::as_deref);
        mnemo_engine::mcp::serve_stdio_with_builtin_attached(p, dir, shared, attaches)
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        mnemo_engine::mcp::serve_stdio_with_spec_attached(p, None, shared, attaches)
    }
}

/// v0.21.2 (REV-022.3): [`serve_builtin`] for pathless `serve --mcp` when no
/// project brain exists at startup (starts unbound and binds via `roots/list`).
fn serve_builtin_lazy(
    shared: Option<mnemo_engine::SharedOptions>,
    attaches: Vec<mnemo_engine::AttachSpec>,
) -> mnemo_engine::Result<()> {
    #[cfg(feature = "embed-candle")]
    {
        let dir = MODEL_DIR.get().and_then(Option::as_deref);
        mnemo_engine::mcp::serve_stdio_lazy_builtin_attached(dir, shared, attaches)
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        mnemo_engine::mcp::serve_stdio_lazy_attached(None, shared, attaches)
    }
}

/// 12.3 step 5: whether the built-in embedder loads without a download
/// (`--model-dir`, or the model already in the cache).
fn builtin_ready() -> bool {
    #[cfg(feature = "embed-candle")]
    {
        MODEL_DIR.get().is_some_and(Option::is_some) || mnemo_engine::builtin::is_installed()
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        false
    }
}

/// 12.3 step 5: the pinned built-in identity, in a build that has it.
fn builtin_identity() -> Option<mnemo_engine::EmbedderIdentity> {
    #[cfg(feature = "embed-candle")]
    {
        Some(mnemo_engine::builtin::identity())
    }
    #[cfg(not(feature = "embed-candle"))]
    {
        None
    }
}

/// Detect the workspace root for root-only `.mnemoignore`, symlink
/// containment, `link --role canonical`, and `render` (`REV-036.2`, `REV-048.1`):
/// git toplevel if inside a git repo, else ancestor containing `.mnemo/project.mnemo`,
/// else cwd.
pub(crate) fn detect_workspace_root() -> Option<std::path::PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    Some(project::workspace_root(&cwd))
}

/// A read-only open with either secret (waiting, as [`open_r`]).
fn open_ro(path: &str, s: &inspect::Secret) -> mnemo_engine::Result<Mnemo> {
    match s {
        inspect::Secret::Passphrase(p) => Mnemo::open_read_only_waiting(path, p, wait_opts()),
        inspect::Secret::Key(k) => Mnemo::open_read_only_waiting_with_key(path, k, wait_opts()),
    }
    .map(warn_notices)
    .map(|mut db| {
        db.set_workspace_root(detect_workspace_root());
        db
    })
}

/// 12.3: say what the handle has to tell its owner (a passphrase on raw-key
/// KDF parameters), once, on stderr.
fn warn_notices(db: Mnemo) -> Mnemo {
    for n in db.notices() {
        eprintln!("warning: {n}");
    }
    NOTICES_SHOWN.store(db.notices().len(), std::sync::atomic::Ordering::Relaxed);
    db
}

/// How many of the open handle's notices [`warn_notices`] has shown.
static NOTICES_SHOWN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// v0.21.0: a command's write, then what the handle found to tell its
/// owner meanwhile (a clock stamp far ahead, 13.7), once, on stderr.
trait FlushNoting {
    fn flush_noting(&mut self) -> std::result::Result<(), String>;
}

impl FlushNoting for Mnemo {
    fn flush_noting(&mut self) -> std::result::Result<(), String> {
        self.flush().map_err(fmt)?;
        warn_late_notices(self);
        Ok(())
    }
}

/// RB-015.1: say what the handle found to tell its owner after it opened
/// (a damaged index, met on the first recall), once, on stderr.
fn warn_late_notices(db: &Mnemo) {
    use std::sync::atomic::Ordering::Relaxed;
    let shown = NOTICES_SHOWN.load(Relaxed);
    for n in db.notices().iter().skip(shown) {
        eprintln!("warning: {n}");
    }
    NOTICES_SHOWN.store(shown.max(db.notices().len()), Relaxed);
}

/// 12.3: where this command's secret came from, and the next source of the
/// same kind that's present, for `info` and for a wrong secret's error.
static SOURCE: std::sync::OnceLock<(String, Option<String>)> = std::sync::OnceLock::new();

/// 12.3 (the keys note, section 6): the secret for the existing brain at
/// `path`. A flag names its source outright. Otherwise the chain picks by
/// the file's kind: `MNEMO_KEY`, `MNEMO_KEY_FILE`, `MNEMO_KEY_COMMAND` or
/// the key store for a key; `MNEMO_PASSPHRASE` or the key store for a
/// passphrase, then the prompt at a terminal.
fn secret_for(
    path: &str,
    pp: &Option<String>,
    key_file: &Option<String>,
) -> std::result::Result<inspect::Secret, String> {
    use mnemo_engine::keys::{self, Resolution, SecretKind};
    if let Some(k) = key_file {
        let _ = SOURCE.set((format!("--key-file ({k})"), None));
        return Ok(inspect::Secret::Key(inspect::read_key_file(k)?));
    }
    if pp.is_some() {
        let _ = SOURCE.set(("--passphrase".into(), None));
        return Ok(inspect::Secret::Passphrase(zeroize::Zeroizing::new(
            passphrase(pp)?,
        )));
    }
    let store = keys::default_store();
    match keys::resolve(path, store.as_deref(), keys::CLI_COMMAND_TIMEOUT).map_err(fmt)? {
        Resolution::Found(r) => {
            for n in &r.notes {
                eprintln!("note: {n}");
            }
            let _ = SOURCE.set((r.source.to_string(), r.next.map(|s| s.to_string())));
            Ok(r.secret)
        }
        Resolution::NoSource { kind, notes } => {
            for n in &notes {
                eprintln!("note: {n}");
            }
            match kind {
                SecretKind::Passphrase => {
                    let p = passphrase(&None)?;
                    let _ = SOURCE.set(("the prompt".into(), None));
                    Ok(inspect::Secret::Passphrase(zeroize::Zeroizing::new(p)))
                }
                SecretKind::Key => Err(format!(
                    "no key for {path}: it uses a key, and none of MNEMO_KEY, MNEMO_KEY_FILE, \
                     MNEMO_KEY_COMMAND or {} has one; pass --key-file, or --passphrase if it \
                     was given a passphrase",
                    store
                        .as_deref()
                        .map(|s| s.describe())
                        .unwrap_or_else(|| "a key store (none in this build yet)".into())
                )),
            }
        }
    }
}

/// v0.21.0 (13.7): a secret as [`Mnemo::merge_files`] takes it.
fn merge_secret(s: &inspect::Secret) -> mnemo_engine::MergeSecret<'_> {
    match s {
        inspect::Secret::Passphrase(p) => mnemo_engine::MergeSecret::Passphrase(p),
        inspect::Secret::Key(k) => mnemo_engine::MergeSecret::Key(k),
    }
}

/// RB-020.6: whether `s` opens the file at `path` (read-only), so `merge`
/// can say which copy a wrong secret was for.
fn opens(path: &str, s: &inspect::Secret) -> bool {
    !matches!(
        match s {
            inspect::Secret::Passphrase(p) => Mnemo::open_read_only(path, p).map(drop),
            inspect::Secret::Key(k) => Mnemo::open_read_only_with_key(path, k).map(drop),
        },
        Err(mnemo_engine::MnemoError::WrongPassphrase)
    )
}

/// v0.21.0 (13.7): the same secret again, for `merge`'s second copy.
fn same_secret(s: &inspect::Secret) -> inspect::Secret {
    match s {
        inspect::Secret::Passphrase(p) => inspect::Secret::Passphrase(p.clone()),
        inspect::Secret::Key(k) => inspect::Secret::Key(k.clone()),
    }
}

/// v0.21.0 (13.7): `merge`'s second copy, given no flag: its own entry in
/// the chain (the key store finds a rekeyed copy by its own salt), else
/// the first copy's secret, never a second prompt.
fn second_copy_secret(
    path: &str,
    first: &inspect::Secret,
) -> std::result::Result<inspect::Secret, String> {
    use mnemo_engine::keys::{self, Resolution};
    let store = keys::default_store();
    match keys::resolve(path, store.as_deref(), keys::CLI_COMMAND_TIMEOUT).map_err(fmt)? {
        Resolution::Found(r) => Ok(r.secret),
        Resolution::NoSource { .. } => Ok(same_secret(first)),
    }
}

/// v0.21.0 (13.7): what `merge` did, as a table or one JSON document. An
/// input's clock running more than an hour ahead is said on stderr too.
/// v0.21.1: today's local date, `YYYY-MM-DD`, from the system's `date`
/// (PowerShell's `Get-Date` on Windows), since the engine has no time-zone
/// data. `None` if that fails or prints anything else.
fn local_date() -> Option<String> {
    #[cfg(windows)]
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-Date -Format yyyy-MM-dd",
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    #[cfg(not(windows))]
    let out = std::process::Command::new("date")
        .arg("+%Y-%m-%d")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let out = out.ok().filter(|o| o.status.success())?;
    let d = String::from_utf8(out.stdout).ok()?.trim().to_string();
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    ok.then_some(d)
}

/// v0.21.1: `mnemo backup`'s report.
fn print_backup_report(brain: &str, r: &mnemo_engine::BackupReport, format: OutputFormat) {
    let name = |p: &std::path::Path| {
        p.file_name().map_or_else(
            || p.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    if matches!(format, OutputFormat::Json | OutputFormat::Jsonl) {
        let paths = |v: &[std::path::PathBuf]| -> Vec<String> {
            v.iter().map(|p| p.display().to_string()).collect()
        };
        let doc = serde_json::json!({
            "brain": brain,
            "path": r.path.display().to_string(),
            "bytes": r.bytes,
            "records": r.records,
            "verified": true,
            "replaced": r.replaced,
            "kept": paths(&r.kept),
            "removed": paths(&r.removed),
        });
        println!("{doc}");
        return;
    }
    let list = |v: &[std::path::PathBuf]| {
        if v.is_empty() {
            "none".to_string()
        } else {
            v.iter().map(|p| name(p)).collect::<Vec<_>>().join(", ")
        }
    };
    println!("backed up {brain}");
    println!("  to       {}", r.path.display());
    if r.replaced {
        println!(
            "  replaced {} (the earlier copy from that date)",
            name(&r.path)
        );
    }
    println!("  bytes    {}", r.bytes);
    println!(
        "  records  {} (verified: every record decrypts and decodes)",
        r.records
    );
    println!("  kept     {}", list(&r.kept));
    println!("  removed  {}", list(&r.removed));
}

fn print_merge_report(
    a: &str,
    b: &str,
    out: &str,
    r: &mnemo_engine::MergeReport,
    format: OutputFormat,
) {
    let names = [a, b];
    for (i, lead) in r.lead_ms.iter().enumerate() {
        if *lead > mnemo_engine::MERGE_LEAD_WARN_MS {
            eprintln!(
                "warning: {}'s clock ran {} min ahead of this one's; its writes count as later \
                 than they were",
                names[i],
                lead / 60_000
            );
        }
    }
    let ids = |v: &[mnemo_engine::Ulid]| v.iter().map(|u| u.to_string()).collect::<Vec<_>>();
    let side = |s: mnemo_engine::MergeSide| names[usize::from(s == mnemo_engine::MergeSide::B)];
    if matches!(format, OutputFormat::Json | OutputFormat::Jsonl) {
        let doc = serde_json::json!({
            "a": a,
            "b": b,
            "out": out,
            "merged": r.merged,
            "both": r.both,
            "a_only": ids(&r.a_only),
            "b_only": ids(&r.b_only),
            "conflicts": r.conflicts,
            "conflict_ids": ids(&r.conflict_ids),
            "removed": ids(&r.removed),
            "dropped": r.dropped,
            "kept_keys": r.kept_keys.iter().map(|k| serde_json::json!({
                "key": k.key,
                "owner": k.owner,
                "deleted_in": k.deleted_in.as_str(),
                "kept": ids(&k.kept),
            })).collect::<Vec<_>>(),
            "renamed": r.renamed.iter().map(|n| serde_json::json!({
                "kind": n.kind,
                "from": n.from,
                "to": n.to,
                "id": n.id.to_string(),
            })).collect::<Vec<_>>(),
            "after_cycles": r.after_cycles,
            "lead_ms": r.lead_ms,
            "hlc_since": r.hlc_since,
            "older_deletes": r.older_deletes,
            "settled": ids(&r.settled),
            "conflict_labels": r
                .conflict_labels
                .iter()
                .map(|(u, l)| (u.to_string(), serde_json::Value::String(l.clone())))
                .collect::<serde_json::Map<_, _>>(),
            "local": r.local,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
        );
        return;
    }
    println!("merged {a} and {b} into {out}: {} records", r.merged);
    println!(
        "  from {a} only: {}, from {b} only: {}, in both: {}",
        r.a_only.len(),
        r.b_only.len(),
        r.both
    );
    if r.conflicts.is_empty() {
        println!("  conflicts: none");
    } else {
        let by_kind: Vec<String> = r
            .conflicts
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect();
        let n = r.conflict_ids.len();
        println!(
            "  conflicts: {} ({n} record{} flagged; `mnemo inspect {out}` lists them)",
            by_kind.join(", "),
            if n == 1 { "" } else { "s" }
        );
        // REV-019.1: the first ten, by id, with a key, slug or finding id
        // where there is one.
        for u in r.conflict_ids.iter().take(MERGE_TABLE_IDS) {
            match r.conflict_labels.get(u) {
                Some(l) => println!("    {u}  {l}"),
                None => println!("    {u}"),
            }
        }
        if n > MERGE_TABLE_IDS {
            println!(
                "    and {} more (`--format json` lists them all)",
                n - MERGE_TABLE_IDS
            );
        }
    }
    println!("  removed, deleted in a copy: {}", r.removed.len());
    if !r.settled.is_empty() {
        println!(
            "  conflict copies settled, their record edited since: {}",
            r.settled.len()
        );
    }
    if r.older_deletes > 0 {
        println!(
            "  older deletes kept as tombstones: {} (deleted rows with none, so a later merge \
             keeps them deleted)",
            r.older_deletes
        );
    }
    if r.dropped > 0 {
        println!(
            "  left out, expired (or messages acked over 30 days ago): {}",
            r.dropped
        );
    }
    if r.local[0] > 0 {
        println!(
            "  plus {}'s claims and presence: {} (not merged: the output keeps the first \
             copy's; the merged count leaves them out)",
            a, r.local[0]
        );
    }
    for k in &r.kept_keys {
        let owner = k
            .owner
            .as_deref()
            .map(|o| format!(" ({o}'s)"))
            .unwrap_or_default();
        println!(
            "  key {}{owner} deleted in {}, written in {}: {} version{} kept",
            k.key,
            side(k.deleted_in),
            side(k.deleted_in.other()),
            k.kept.len(),
            if k.kept.len() == 1 { "" } else { "s" }
        );
    }
    for n in &r.renamed {
        println!("  renamed {} {} to {}", n.kind, n.from, n.to);
    }
    for c in &r.after_cycles {
        println!("  task `after` cycle: {}", c.join(" -> "));
    }
    let since: Vec<String> = r
        .hlc_since
        .iter()
        .zip(names)
        .map(|(t, name)| {
            let when = t.map_or_else(
                || "no v0.21 write yet".to_string(),
                |t| mnemo_engine::date_of((t / 1000) as i64),
            );
            format!("{name}: {when}")
        })
        .collect();
    println!(
        "note: deletes an older build made are applied while the copy still holds them as \
         deleted rows; ones the file has since dropped (a compaction does, and so does a \
         commit once a quarter of its rows are deleted) aren't known (the first v0.21 \
         write: {})",
        since.join(", ")
    );
    if !r.removed.is_empty() {
        println!("note: {a} and {b} still hold the records the merge removed");
    }
}

/// REV-019.1: how many flagged records the merge table lists by id.
const MERGE_TABLE_IDS: usize = 10;

/// A read-write open with either secret (waiting, as [`open_w`]).
fn open_rw(path: &str, s: &inspect::Secret, op: &str) -> mnemo_engine::Result<Mnemo> {
    match s {
        inspect::Secret::Passphrase(p) => Mnemo::open_exclusive(path, p, op, wait_opts()),
        inspect::Secret::Key(k) => Mnemo::open_exclusive_with_key(path, k, op, wait_opts()),
    }
    .map(warn_notices)
    .map(|mut db| {
        // 13a: what this command writes carries its agent's name.
        db.set_author(env_identity().0);
        // v0.28.0 (`REV-036.2`): attach workspace root for `.mnemoignore` + symlink containment.
        db.set_workspace_root(detect_workspace_root());
        db
    })
}

/// 13a: this process's agent id and role, from `MNEMO_AGENT` and
/// `MNEMO_ROLE` (each 1 to 64 of letters, digits, `.`, `_`, `-`). One that
/// isn't valid is left out, with a note on stderr the first time.
pub(crate) fn env_identity() -> (Option<String>, Option<String>) {
    static NOTED: std::sync::Once = std::sync::Once::new();
    let read = |name: &str| -> Option<String> {
        let v = std::env::var(name).ok()?;
        let v = v.trim().to_string();
        if v.is_empty() {
            return None;
        }
        if mnemo_engine::valid_agent_id(&v) {
            Some(v)
        } else {
            NOTED.call_once(|| {
                eprintln!(
                    "mnemo: note: {name} isn't 1 to 64 of letters, digits, '.', '_' and '-'; \
                     it's ignored"
                )
            });
            None
        }
    };
    (read("MNEMO_AGENT"), read("MNEMO_ROLE"))
}

/// Who a coordination command runs as. Each falls back to `MNEMO_AGENT` and
/// `MNEMO_ROLE`.
#[derive(clap::Args, Debug, Default)]
struct AsArgs {
    /// The agent you are (default `MNEMO_AGENT`).
    #[arg(long = "as", value_name = "AGENT", global = true)]
    agent: Option<String>,
    /// Your role (default `MNEMO_ROLE`): `inbox` shows what's sent to
    /// `role:<role>`.
    #[arg(long, value_name = "ROLE", global = true)]
    role: Option<String>,
}

impl AsArgs {
    /// RB-013.4: [`AsArgs::resolve`] for a write (`post`, `task add`, the
    /// claim writes): an invalid `MNEMO_AGENT` or `MNEMO_ROLE` is an error,
    /// not a note, since the write would go out from nobody.
    fn resolve_for_write(&self) -> std::result::Result<(Option<String>, Option<String>), String> {
        for (name, given) in [("MNEMO_AGENT", &self.agent), ("MNEMO_ROLE", &self.role)] {
            if given.is_some() {
                continue;
            }
            if let Ok(v) = std::env::var(name) {
                let v = v.trim();
                if !v.is_empty() && !mnemo_engine::valid_agent_id(v) {
                    return Err(format!(
                        "{name} isn't 1 to 64 of letters, digits, '.', '_' and '-'; fix it, or \
                         give --as/--role"
                    ));
                }
            }
        }
        self.resolve()
    }

    /// The agent and role, checked.
    fn resolve(&self) -> std::result::Result<(Option<String>, Option<String>), String> {
        let (env_agent, env_role) = env_identity();
        let check = |flag: &str, v: &Option<String>| -> std::result::Result<(), String> {
            match v {
                Some(x) if !mnemo_engine::valid_agent_id(x) => Err(format!(
                    "{flag} {x:?}: 1 to 64 of letters, digits, '.', '_' and '-'"
                )),
                _ => Ok(()),
            }
        };
        check("--as", &self.agent)?;
        check("--role", &self.role)?;
        Ok((
            self.agent.clone().or(env_agent),
            self.role.clone().or(env_role),
        ))
    }
}

/// RB-013.1: the line that says coordination records are tagged as facts
/// (an older mnemo rewrote this brain), when any are.
fn mistagged_line(db: &mut mnemo_engine::Mnemo) -> Option<String> {
    let n = db.mistagged_coordination().ok()?;
    (n > 0).then(|| {
        format!(
            "{n} coordination record{} tagged as facts (an older mnemo rewrote this brain); \
             `mnemo compact` fixes it",
            if n == 1 { " is" } else { "s are" }
        )
    })
}

/// RB-013.1: the same, once per process, on stderr, for the coordination
/// commands.
fn note_mistagged(db: &mut mnemo_engine::Mnemo) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if let Some(line) = mistagged_line(db) {
        ONCE.call_once(|| eprintln!("mnemo: warning: {line}"));
    }
}

/// 13a: a lease: seconds, or a number with `s`, `m`, `h` or `d`.
fn parse_ttl(s: &str) -> std::result::Result<i64, String> {
    let s = s.trim();
    let bad = || format!("--ttl {s:?}: seconds, or 90s, 15m, 2h");
    let (n, mult) = match s.char_indices().last() {
        Some((i, 's')) => (&s[..i], 1),
        Some((i, 'm')) => (&s[..i], 60),
        Some((i, 'h')) => (&s[..i], 3_600),
        Some((i, 'd')) => (&s[..i], 86_400),
        _ => (s, 1),
    };
    n.parse::<i64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .ok_or_else(bad)
}

/// One message as a table row: its id, sender, recipient and subject, then
/// its body, indented.
fn print_message(m: &mnemo_engine::Message) {
    println!(
        "{}  {} -> {}  [{}{}]  {}",
        m.id,
        m.from,
        m.to,
        m.status,
        if m.hops > 0 {
            format!(", hop {}", m.hops)
        } else {
            String::new()
        },
        m.subject
    );
    for l in m.body.lines() {
        println!("    {l}");
    }
    if !m.refs.is_empty() {
        println!("    refs: {}", m.refs.join(", "));
    }
}

fn message_json(m: &mnemo_engine::Message) -> serde_json::Value {
    serde_json::json!({
        "id": m.id.to_string(), "to": m.to, "from": m.from, "subject": m.subject,
        "body": m.body, "refs": m.refs, "conversation": m.conversation, "hops": m.hops,
        "status": m.status, "delivery": m.delivery, "created_at": m.created_at,
        "acked_at": m.acked_at,
    })
}

/// Visibility and freshness on a write (`remember`, `update`).
#[derive(clap::Args, Debug, Default)]
struct FreshArgs {
    /// `public`, `team` (the default) or `private`: a filter, not a
    /// security boundary, until per-agent keys.
    #[arg(long, value_parser = ["public", "team", "private"])]
    visibility: Option<String>,
    /// When to look at it again: `30d`, `12h`, `2w`, a date
    /// (`2026-12-01`), or unix seconds.
    #[arg(long, value_name = "WHEN")]
    review_by: Option<String>,
    /// When the content was true: `3d` (ago), a date, or unix seconds.
    /// Left out, it's when it was written.
    #[arg(long, value_name = "WHEN")]
    as_of: Option<String>,
    /// Repeatable artifact-agnostic reference (`src/lib.rs`,
    /// `file:src/lib.rs`, `git:<sha>`, `pr:<n>`, `doc:<name>[@<ver>]`,
    /// `campaign:<slug>`, `url:<url>`, `ticket:<id>`).
    #[arg(long = "ref", value_name = "REF")]
    refs: Vec<String>,
    /// Repeatable linked memory ULID or key.
    #[arg(long = "link", value_name = "ID|KEY")]
    links: Vec<String>,
    /// Originating thread id (L0->L2 provenance).
    #[arg(long, value_name = "THREAD")]
    source_thread: Option<String>,
    /// Originating turn range, e.g. `10..24`.
    #[arg(long, value_name = "FROM..TO")]
    source_turns: Option<String>,
    /// Epistemic tag (`fact` or `hypothesis`).
    #[arg(long, value_parser = ["fact", "hypothesis"])]
    epistemic: Option<String>,
    /// Explicitly confirm this memory as a verified `[Fact]` at write time
    /// (`confirmed_via=cli`).
    #[arg(long)]
    confirm: bool,
    /// Mark this memory as a zero-omission pinned invariant (`_mnemo.pinned =
    /// true`).
    #[arg(long, conflicts_with = "no_pin")]
    pin: bool,
    /// Clear `_mnemo.pinned` and `_mnemo.pin_scope` (on `update`).
    #[arg(long = "no-pin", conflicts_with_all = ["pin", "pin_scope"])]
    no_pin: bool,
    /// Logical pin scope (`_mnemo.pin_scope`, implies `--pin`).
    #[arg(long = "pin-scope", value_name = "SCOPE")]
    pin_scope: Option<String>,
}

impl FreshArgs {
    /// The caller keys these set, checked.
    fn keys(
        &self,
        actor: Option<&str>,
        is_update: bool,
    ) -> std::result::Result<serde_json::Map<String, serde_json::Value>, String> {
        if self.confirm && self.epistemic.as_deref() == Some("hypothesis") {
            return Err("--confirm conflicts with --epistemic hypothesis".into());
        }
        let mut m = serde_json::Map::new();
        if let Some(v) = &self.visibility {
            m.insert(mnemo_engine::MNEMO_META_VISIBILITY.into(), v.clone().into());
        }
        if let Some(w) = &self.review_by {
            m.insert(
                mnemo_engine::MNEMO_META_REVIEW_BY.into(),
                parse_when(w, true)
                    .map_err(|e| format!("--review-by: {e}"))?
                    .into(),
            );
        }
        if let Some(w) = &self.as_of {
            m.insert(
                mnemo_engine::MNEMO_META_AS_OF.into(),
                parse_when(w, false)
                    .map_err(|e| format!("--as-of: {e}"))?
                    .into(),
            );
        }
        if !self.refs.is_empty() {
            let val = serde_json::Value::Array(
                self.refs
                    .iter()
                    .cloned()
                    .map(serde_json::Value::String)
                    .collect(),
            );
            mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_REFS, &val)
                .map_err(|e| format!("--ref: {e}"))?;
            m.insert(mnemo_engine::MNEMO_META_REFS.into(), val);
        }
        if !self.links.is_empty() {
            let val = serde_json::Value::Array(
                self.links
                    .iter()
                    .cloned()
                    .map(serde_json::Value::String)
                    .collect(),
            );
            mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_LINKS, &val)
                .map_err(|e| format!("--link: {e}"))?;
            m.insert(mnemo_engine::MNEMO_META_LINKS.into(), val);
        }
        if self.no_pin {
            if !is_update {
                return Err(
                    "--no-pin is only valid on `mnemo update` (or use `mnemo unpin`)".into(),
                );
            }
            m.insert(
                mnemo_engine::MNEMO_META_PINNED.into(),
                serde_json::Value::Null,
            );
            m.insert(
                mnemo_engine::MNEMO_META_PIN_SCOPE.into(),
                serde_json::Value::Null,
            );
        } else if self.pin || self.pin_scope.is_some() {
            m.insert(
                mnemo_engine::MNEMO_META_PINNED.into(),
                serde_json::Value::Bool(true),
            );
            if let Some(ref sc) = self.pin_scope {
                let val = serde_json::Value::String(sc.clone());
                mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_PIN_SCOPE, &val)
                    .map_err(|e| format!("--pin-scope: {e}"))?;
                m.insert(mnemo_engine::MNEMO_META_PIN_SCOPE.into(), val);
            }
        }
        if let Some(st) = &self.source_thread {
            let val = serde_json::Value::String(st.clone());
            mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_SOURCE_THREAD, &val)
                .map_err(|e| format!("--source-thread: {e}"))?;
            m.insert(mnemo_engine::MNEMO_META_SOURCE_THREAD.into(), val);
        }
        if let Some(tr) = &self.source_turns {
            let val = serde_json::Value::String(tr.clone());
            mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_SOURCE_TURNS, &val)
                .map_err(|e| format!("--source-turns: {e}"))?;
            m.insert(mnemo_engine::MNEMO_META_SOURCE_TURNS.into(), val);
        }
        if self.confirm {
            // RB-026.1: only set `_mnemo.epistemic = "fact"` on the incoming
            // Memory; `_mnemo.confirmed_at/by/via` are stamped exclusively by
            // `Mnemo::confirm_memory` after the write so keyed `--confirm`
            // re-runs stay idempotent and preserve historical `confirmed_at`.
            m.insert(
                mnemo_engine::MNEMO_META_EPISTEMIC.into(),
                serde_json::Value::String("fact".into()),
            );
        } else if let Some(ep) = &self.epistemic {
            let val = serde_json::Value::String(ep.clone());
            mnemo_engine::check_caller_key(mnemo_engine::MNEMO_META_EPISTEMIC, &val)
                .map_err(|e| format!("--epistemic: {e}"))?;
            m.insert(mnemo_engine::MNEMO_META_EPISTEMIC.into(), val);
        }
        let _ = (actor, is_update);
        Ok(m)
    }

    fn confirm_opts(&self, actor: Option<&str>, via: &str) -> Option<mnemo_engine::ConfirmOpts> {
        if !self.confirm {
            return None;
        }
        let by = actor
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                std::env::var("MNEMO_AGENT")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| "user".to_string());
        Some(mnemo_engine::ConfirmOpts::via(via).by(by))
    }
}

/// A time as unix seconds: a duration from now (`30d`, `12h`, `2w`, `90m`,
/// `45s`; ahead when `ahead`, else ago), a date (`YYYY-MM-DD`, midnight UTC),
/// or a whole number of unix seconds.
fn parse_when(s: &str, ahead: bool) -> std::result::Result<i64, String> {
    let s = s.trim();
    if let Ok(n) = s.parse::<i64>() {
        return if n >= 0 {
            Ok(n)
        } else {
            Err(format!("{s:?} is before 1970"))
        };
    }
    let bad = || format!("{s:?} isn't a duration (30d, 12h), a date (2026-12-01) or unix seconds");
    if let Some((_, mult)) = [
        ('w', 604_800),
        ('d', 86_400),
        ('h', 3_600),
        ('m', 60),
        ('s', 1),
    ]
    .iter()
    .find(|(u, _)| s.ends_with(*u))
    {
        let n: i64 = s[..s.len() - 1].parse().map_err(|_| bad())?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let d = n.checked_mul(*mult).ok_or_else(bad)?;
        return Ok(if ahead { now + d } else { (now - d).max(0) });
    }
    let parts: Vec<&str> = s.split('-').collect();
    if let [y, m, d] = parts[..] {
        let (y, m, d): (i64, i64, i64) = (
            y.parse().map_err(|_| bad())?,
            m.parse().map_err(|_| bad())?,
            d.parse().map_err(|_| bad())?,
        );
        if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 1970 {
            return Err(bad());
        }
        // Days from 1970-01-01 to the date (the civil-from-days inverse).
        let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
        let era = yy.div_euclid(400);
        let yoe = yy - era * 400;
        let doy = (153 * mm + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        return Ok(days * 86_400);
    }
    Err(bad())
}

/// Like [`passphrase`] but for *new* passphrases on `init` / `rekey`:
/// double-prompts and rejects mismatches. Non-interactive paths (`--flag`,
/// env var) skip the double-prompt and use the value directly.
fn new_passphrase(arg: &Option<String>, env_var: &str) -> std::result::Result<String, String> {
    if let Some(p) = arg {
        eprintln!(
            "warning: passing the passphrase as a flag is insecure; it lands \
             in shell history and process listings. Prefer the {env_var} env \
             var, or omit both to be prompted twice."
        );
        return Ok(p.clone());
    }
    if let Ok(p) = std::env::var(env_var) {
        return Ok(p);
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return Err(format!("no passphrase: pass the flag or set {env_var}"));
    }
    prompt_new_passphrase()
}

/// 12.3 step 3: the brain `serve --mcp` opens. A relative path is resolved
/// against `CLAUDE_PROJECT_DIR` when Claude Code set it (absolute) in the
/// server's environment, else against the working directory. Claude Code's
/// docs (code.claude.com/docs/en/mcp, 2026-11-14): "This variable is set in
/// the server's environment, not in Claude Code's own environment, so
/// referencing it via `${VAR}` expansion in the `command` or `args` of a
/// project-scoped `.mcp.json` entry … requires a default such as
/// `${CLAUDE_PROJECT_DIR:-.}`", and the variable is there "so your server can
/// resolve project-relative paths without depending on the working
/// directory". So `mcp install`'s `${CLAUDE_PROJECT_DIR:-.}/<path>` reaches
/// the server as `./<path>`, and is resolved here. A missing brain is an
/// error: the server never creates one.
fn serve_path(path: &str) -> std::result::Result<std::path::PathBuf, String> {
    let given = std::path::Path::new(path);
    let project = std::env::var_os("CLAUDE_PROJECT_DIR")
        .map(std::path::PathBuf::from)
        .filter(|d| d.is_absolute());
    let resolved = match (&project, given.is_relative()) {
        (Some(dir), true) => {
            let r = dir.join(given);
            eprintln!(
                "mnemo mcp: {path} is relative to CLAUDE_PROJECT_DIR: {}",
                r.display()
            );
            r
        }
        _ => given.to_path_buf(),
    };
    if !resolved.is_file() {
        return Err(format!(
            "no brain at {}; the MCP server never creates one (make one with `mnemo init`)",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// Ask for a new passphrase twice, without echo (`init --ask-passphrase`,
/// and `new_passphrase` at a terminal).
fn prompt_new_passphrase() -> std::result::Result<String, String> {
    let first = rpassword::prompt_password("New passphrase: ")
        .map_err(|e| format!("failed to read passphrase: {e}"))?;
    let second = rpassword::prompt_password("Confirm passphrase: ")
        .map_err(|e| format!("failed to read passphrase: {e}"))?;
    if first != second {
        return Err("passphrases do not match".to_string());
    }
    Ok(first)
}

/// 12.3 (the keys note, section 7): show a new key's recovery code under the
/// display rule, or say why it wasn't shown and how to see it later.
fn show_recovery_code(path: &str, key: &[u8; 32]) {
    use mnemo_engine::keys;
    match keys::display::refusal_reason() {
        None => {
            if let Err(e) = keys::display::show(&keys::recovery::encode(key)) {
                eprintln!(
                    "note: the recovery code couldn't be shown ({e}); run `mnemo recovery-code \
                     {path}` in a terminal of your own"
                );
            }
        }
        Some(why) => eprintln!(
            "note: {} ({why})",
            keys::display::REFUSAL.replace("<file>", path)
        ),
    }
}

/// Resolve a query vector from CLI input, accepting exactly one of:
///
/// - `inline`: comma-separated floats from `--query`
/// - `file`: path to a file (or `-` for stdin) from `--query-file`,
///   containing a JSON array, comma-separated floats, or whitespace /
///   newline-separated floats (auto-detected)
///
/// Clap's `conflicts_with` enforces the "not both" half; this fn enforces
/// the "at least one" half. Wrap the `(query, query_file)` pair from any
/// CLI variant in one call: `let vec = resolve_query(query, query_file)?;`
fn resolve_query(
    inline: Option<String>,
    file: Option<String>,
) -> std::result::Result<Vec<f32>, String> {
    let text = match (inline, file) {
        (Some(s), None) => s,
        (None, Some(p)) => {
            if p == "-" {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("reading stdin: {e}"))?;
                buf
            } else {
                std::fs::read_to_string(&p).map_err(|e| format!("reading {p}: {e}"))?
            }
        }
        (Some(_), Some(_)) => {
            // Clap's conflicts_with should catch this before we get here.
            return Err("pass only one of --query or --query-file".into());
        }
        (None, None) => {
            return Err("missing query: pass --query <floats> or --query-file <path|->".into());
        }
    };
    parse_query_text(&text)
}

/// Parse a query vector from a text blob. Tries JSON-array form first if
/// the input starts with `[`; otherwise splits on commas, whitespace, and
/// newlines and parses each non-empty token as `f32`.
fn parse_query_text(text: &str) -> std::result::Result<Vec<f32>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("query text was empty".into());
    }
    if trimmed.starts_with('[') {
        return serde_json::from_str::<Vec<f32>>(trimmed)
            .map_err(|e| format!("invalid JSON array of floats: {e}"));
    }
    trimmed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|t| {
            t.parse::<f32>()
                .map_err(|e| format!("bad float '{t}': {e}"))
        })
        .collect()
}

fn parse_ulid(s: &str) -> std::result::Result<Ulid, String> {
    Ulid::from_string(s.trim()).map_err(|e| format!("bad ULID '{s}': {e}"))
}

/// Phase 12.6: parse one `--filter` expression and append it to `f`.
///
/// Grammar (left-to-right first match wins):
///
/// * `key:exists`           → [`FilterTerm::Exists`]
/// * `key:in=a,b,c`         → [`FilterTerm::In`] over the comma-split values
/// * `key:gte=NUM`          → [`FilterTerm::Range`] with `min = Some(NUM)`
/// * `key:lte=NUM`          → [`FilterTerm::Range`] with `max = Some(NUM)`
/// * `key=value`            → [`FilterTerm::Eq`] with the value parsed below
///
/// Values are tried as JSON first (so numbers, booleans, null, arrays
/// and quoted strings round-trip through serde cleanly); anything else
/// is treated as a plain string.
/// v0.20.2 (G3): a filter for one thread's saved turns.
fn thread_filter(f: mnemo_engine::Filter, thread: String) -> mnemo_engine::Filter {
    f.metadata_eq(
        mnemo_engine::MNEMO_META_THREAD,
        serde_json::Value::String(thread),
    )
    .metadata_eq(
        mnemo_engine::MNEMO_META_KIND,
        serde_json::Value::String(mnemo_engine::MNEMO_META_KIND_TURN.into()),
    )
}

fn parse_filter_expr(
    expr: &str,
    f: mnemo_engine::Filter,
) -> std::result::Result<mnemo_engine::Filter, String> {
    // `key:exists` — no `=` at all.
    if let Some(key) = expr.strip_suffix(":exists") {
        if key.is_empty() {
            return Err(format!("empty key in --filter '{expr}'"));
        }
        return Ok(f.metadata_exists(key.to_string()));
    }
    // Everything else needs a `=`.
    let (lhs, rhs) = expr
        .split_once('=')
        .ok_or_else(|| format!("bad --filter '{expr}': expected key=value or key:op=value"))?;

    // Split off a `:op` suffix on the lhs (e.g. `score:gte`).
    let (key, op) = match lhs.split_once(':') {
        Some((k, o)) => (k, Some(o)),
        None => (lhs, None),
    };
    if key.is_empty() {
        return Err(format!("empty key in --filter '{expr}'"));
    }

    match op {
        Some("in") => {
            let values: Vec<serde_json::Value> = rhs
                .split(',')
                .map(|s| parse_filter_value(s.trim()))
                .collect();
            Ok(f.metadata_in(key.to_string(), values))
        }
        Some("gte") => {
            let n: f64 = rhs
                .parse()
                .map_err(|e| format!("bad :gte number in --filter '{expr}': {e}"))?;
            Ok(f.metadata_range(key.to_string(), Some(n), None))
        }
        Some("lte") => {
            let n: f64 = rhs
                .parse()
                .map_err(|e| format!("bad :lte number in --filter '{expr}': {e}"))?;
            Ok(f.metadata_range(key.to_string(), None, Some(n)))
        }
        Some(other) => Err(format!(
            "unknown operator ':{other}' in --filter '{expr}' (want :exists, :in, :gte, :lte)"
        )),
        None => Ok(f.metadata_eq(key.to_string(), parse_filter_value(rhs))),
    }
}

/// Parse one filter value. Try JSON first so numbers, booleans, null and
/// quoted strings deserialize cleanly; otherwise fall back to a plain
/// string.
fn parse_filter_value(s: &str) -> serde_json::Value {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
        v
    } else {
        serde_json::Value::String(s.to_string())
    }
}

fn parse_memory_types(s: &str) -> std::result::Result<Vec<MemoryType>, String> {
    s.split(',')
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(|t| MemoryType::parse(t).ok_or_else(|| format!("unknown memory type '{t}'")))
        .collect()
}

fn parse_metric(s: &str) -> std::result::Result<Metric, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "cosine" | "cos" => Ok(Metric::Cosine),
        "l2" | "euclidean" => Ok(Metric::L2),
        "dot" | "ip" => Ok(Metric::Dot),
        other => Err(format!("unknown metric '{other}' (use cosine, l2, or dot)")),
    }
}

/// Output format for `mnemo boot`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "lowercase")]
enum BootFormat {
    /// Framed, escaped, budgeted Markdown text (default).
    Text,
    /// Structured JSON object with the same fields.
    Json,
}

/// Output format shared by the exploration commands.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
#[clap(rename_all = "lowercase")]
enum OutputFormat {
    /// Human-readable text rows.
    #[value(alias = "text")]
    Table,
    /// One JSON document per response.
    Json,
    /// JSON Lines (one record per line) — pipeline-friendly.
    Jsonl,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            OutputFormat::Table => "table",
            OutputFormat::Json => "json",
            OutputFormat::Jsonl => "jsonl",
        })
    }
}

/// Truncate a string to `max` chars (not bytes), suffixing `…` when cut.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Serialize a memory as JSON, optionally stripping the embedding.
fn memory_to_json(m: &Memory, include_vector: bool) -> serde_json::Value {
    let mut v = serde_json::to_value(m).unwrap_or_else(|_| serde_json::json!({}));
    if !include_vector {
        if let Some(obj) = v.as_object_mut() {
            obj.remove("vector");
        }
    }
    v
}

/// Print a single memory in the requested format.
/// `whole` prints a table row's content in full (one `get`); lists cut it
/// at 80 characters.
fn print_memory(
    m: &Memory,
    format: OutputFormat,
    verbose: bool,
    include_vector: bool,
    whole: bool,
) {
    match format {
        OutputFormat::Table => {
            let id = m.id.to_string();
            let imp = format!("imp={:.2}", m.importance);
            if verbose {
                println!(
                    "{}  [{}]  agent={}  {}",
                    id,
                    m.memory_type.as_str(),
                    m.agent_id,
                    imp
                );
                println!("  content : {}", m.content);
                if let Some(sid) = &m.session_id {
                    println!("  session : {sid}");
                }
                println!(
                    "  scope   : {}",
                    match m.scope {
                        mnemo_engine::Scope::Private => "private",
                        mnemo_engine::Scope::Shared => "shared",
                    }
                );
                println!(
                    "  times   : created={}  accessed={}  access_count={}",
                    m.created_at, m.accessed_at, m.access_count
                );
                if let Some(ttl) = m.ttl_secs {
                    println!("  ttl_secs: {ttl}");
                }
                if !m.metadata.is_empty() {
                    let meta = serde_json::Value::Object(m.metadata.clone());
                    println!("  meta    : {meta}");
                }
            } else {
                println!(
                    "{}  [{}]  agent={}  {}  {}",
                    id,
                    m.memory_type.as_str(),
                    m.agent_id,
                    imp,
                    if whole {
                        m.content.clone()
                    } else {
                        truncate(&m.content, 80)
                    },
                );
            }
        }
        OutputFormat::Json => {
            let v = memory_to_json(m, include_vector);
            println!(
                "{}",
                serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
            );
        }
        OutputFormat::Jsonl => {
            let v = memory_to_json(m, include_vector);
            println!(
                "{}",
                serde_json::to_string(&v).unwrap_or_else(|_| "{}".into())
            );
        }
    }
}

/// Print a list of memories with a header line in table mode.
fn print_memories(items: &[Memory], total: usize, format: OutputFormat, include_vector: bool) {
    match format {
        OutputFormat::Table => {
            if items.is_empty() {
                println!("no memories");
                return;
            }
            println!("showing {} of {} memories", items.len(), total);
            for m in items {
                print_memory(m, OutputFormat::Table, false, false, false);
            }
        }
        OutputFormat::Json => {
            let arr: Vec<_> = items
                .iter()
                .map(|m| memory_to_json(m, include_vector))
                .collect();
            let doc = serde_json::json!({ "total": total, "count": arr.len(), "memories": arr });
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
            );
        }
        OutputFormat::Jsonl => {
            for m in items {
                println!(
                    "{}",
                    serde_json::to_string(&memory_to_json(m, include_vector))
                        .unwrap_or_else(|_| "{}".into())
                );
            }
        }
    }
}

/// Print recall hits with the score/similarity columns up front.
fn print_recall_hits(hits: &[RecallResult], format: OutputFormat, hint: Option<&str>) {
    match format {
        OutputFormat::Table => {
            if hits.is_empty() {
                if let Some(h) = hint {
                    println!("{h}");
                } else {
                    println!("no results");
                }
                return;
            }
            for h in hits {
                println!(
                    "score={:.3}  sim={:.3}  [{}]  {}  {}",
                    h.score,
                    h.similarity,
                    h.memory.memory_type.as_str(),
                    h.memory.id,
                    truncate(&h.memory.content, 80),
                );
            }
        }
        OutputFormat::Json => {
            let arr: Vec<_> = hits
                .iter()
                .map(|h| {
                    serde_json::json!({
                        "score": h.score,
                        "similarity": h.similarity,
                        "memory": memory_to_json(&h.memory, false),
                    })
                })
                .collect();
            let mut doc = serde_json::json!({ "count": arr.len(), "hits": arr });
            if let Some(h) = hint {
                doc["hint"] = serde_json::Value::String(h.to_string());
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
            );
        }
        OutputFormat::Jsonl => {
            if hits.is_empty() {
                if let Some(h) = hint {
                    eprintln!("{h}");
                }
            }
            for h in hits {
                let line = serde_json::json!({
                    "score": h.score,
                    "similarity": h.similarity,
                    "memory": memory_to_json(&h.memory, false),
                });
                println!(
                    "{}",
                    serde_json::to_string(&line).unwrap_or_else(|_| "{}".into())
                );
            }
        }
    }
}

/// Repeatable `--attach` CLI flags plus semicolon-delimited `MNEMO_ATTACH` env
/// var.
#[derive(clap::Args, Clone, Debug, Default)]
struct AttachArgs {
    /// Attach an extra `.mnemo` brain for this command (`<alias>:<path>[:ro|:rw]`,
    /// default `:ro`). Repeatable. Also reads `MNEMO_ATTACH` (semicolon-delimited;
    /// in POSIX shells quote `;`, e.g.
    /// `MNEMO_ATTACH='personal:~/.mnemo/personal.mnemo:ro;ops:/path/ops.mnemo'`).
    #[arg(long = "attach", value_name = "SPEC")]
    attach: Vec<String>,
}

impl AttachArgs {
    fn has_any(&self) -> bool {
        !self.attach.is_empty() || std::env::var_os("MNEMO_ATTACH").is_some_and(|v| !v.is_empty())
    }

    fn resolve_specs(
        &self,
        primary: Option<&std::path::Path>,
    ) -> std::result::Result<Vec<mnemo_engine::AttachSpec>, String> {
        let mut specs = Vec::new();
        if let Ok(env_raw) = std::env::var("MNEMO_ATTACH") {
            if !env_raw.trim().is_empty() {
                let parsed = mnemo_engine::AttachSpec::parse_env_list(&env_raw).map_err(fmt)?;
                specs.extend(parsed);
            }
        }
        for raw in &self.attach {
            let parsed = mnemo_engine::AttachSpec::parse(raw).map_err(fmt)?;
            specs.push(parsed);
        }
        if !specs.is_empty() {
            mnemo_engine::AttachSpec::validate_list(&specs, primary).map_err(fmt)?;
        }
        Ok(specs)
    }
}

/// Resolve the write target brain path for `remember`, `update`, and `forget`.
/// Never falls back silently from an attached `:ro` brain to primary.
fn resolve_write_target_path(
    primary_path: &str,
    attach: &AttachArgs,
    brain: Option<&str>,
) -> std::result::Result<String, String> {
    let primary_opt = (!primary_path.is_empty()).then(|| std::path::Path::new(primary_path));
    let specs = attach.resolve_specs(primary_opt)?;
    let normalized = brain.map(|b| b.trim().to_ascii_lowercase());
    match normalized.as_deref() {
        None | Some("primary") => {
            if primary_path.is_empty() {
                Err(
                    "no project brain here; create one with `mnemo init`, pass a brain path, \
                     or target a `:rw` attached brain with `--brain <alias>`"
                        .into(),
                )
            } else {
                Ok(primary_path.to_string())
            }
        }
        Some(alias) => {
            let Some(spec) = specs.iter().find(|s| s.alias.eq_ignore_ascii_case(alias)) else {
                return Err(format!(
                    "attached brain '{alias}' is not attached (pass --attach {alias}:<path>:rw \
                     or set MNEMO_ATTACH)"
                ));
            };
            if spec.mode == mnemo_engine::AttachMode::ReadOnly {
                return Err(format!(
                    "attached brain '{alias}' is read-only (:ro); writes require explicit :rw \
                     attachment (e.g. --attach {alias}:{}:rw) and never fall back to primary",
                    spec.path.display()
                ));
            }
            if spec.auto_discovered {
                mnemo_engine::check_auto_discovered_path(&spec.path).map_err(fmt)?;
            }
            Ok(spec.path.to_string_lossy().into_owned())
        }
    }
}

/// Non-interactive secret resolver for an attached brain: tries the standard
/// per-file key chain (env + OS keychain) first, falling back to an explicit
/// CLI `--passphrase` / `--key-file` when the file has no keychain/env source.
fn resolve_attached_secret(
    path: &std::path::Path,
    pp: &Option<String>,
    key_file: &Option<String>,
) -> mnemo_engine::Result<mnemo_engine::keys::Secret> {
    use mnemo_engine::keys::{self, Resolution, SecretKind};
    let store = keys::default_store();
    match keys::resolve(path, store.as_deref(), keys::CLI_COMMAND_TIMEOUT)? {
        Resolution::Found(r) => Ok(r.secret),
        Resolution::NoSource { kind, .. } => match kind {
            SecretKind::Passphrase => {
                if let Some(p) = pp {
                    return Ok(mnemo_engine::keys::Secret::Passphrase(
                        zeroize::Zeroizing::new(p.clone()),
                    ));
                }
                Err(mnemo_engine::MnemoError::WrongPassphrase)
            }
            SecretKind::Key => {
                if let Some(kf) = key_file {
                    let key =
                        inspect::read_key_file(kf).map_err(mnemo_engine::MnemoError::Invalid)?;
                    return Ok(mnemo_engine::keys::Secret::Key(key));
                }
                Err(mnemo_engine::MnemoError::Invalid(format!(
                    "no key available for {}",
                    path.display()
                )))
            }
        },
    }
}

fn open_shared_with_secret(
    path: &std::path::Path,
    secret: &inspect::Secret,
    opts: mnemo_engine::SharedOptions,
) -> mnemo_engine::Result<mnemo_engine::SharedMnemo> {
    match secret {
        inspect::Secret::Passphrase(p) => Mnemo::open_shared(path, p, opts),
        inspect::Secret::Key(k) => Mnemo::open_shared_with_key(path, k, opts),
    }
}

#[derive(Clone, Debug, serde::Serialize)]
struct AttachedBrainSummary {
    alias: String,
    path: String,
    mode: String,
    healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    degraded_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_memories: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    embedder_name: Option<String>,
    embedder_parity: String,
}

fn inspect_attached_brains(
    specs: &[mnemo_engine::AttachSpec],
    primary_dims: Option<usize>,
    primary_embedder: Option<&mnemo_engine::EmbedderIdentity>,
    pp: &Option<String>,
    key_file: &Option<String>,
) -> Vec<AttachedBrainSummary> {
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let base = |reason: String| AttachedBrainSummary {
            alias: spec.alias.clone(),
            path: spec.path.display().to_string(),
            mode: spec.mode.as_str().to_string(),
            healthy: false,
            degraded_reason: Some(reason),
            live_memories: None,
            dimensions: None,
            embedder_name: None,
            embedder_parity: "unavailable".into(),
        };
        if spec.auto_discovered {
            if let Err(e) = mnemo_engine::check_auto_discovered_path(&spec.path) {
                out.push(base(e.to_string()));
                continue;
            }
        }
        let secret = match resolve_attached_secret(&spec.path, pp, key_file) {
            Ok(s) => s,
            Err(e) => {
                out.push(base(e.to_string()));
                continue;
            }
        };
        let path_str = spec.path.to_string_lossy();
        let mut db = match open_ro(&path_str, &secret) {
            Ok(db) => db,
            Err(e) => {
                out.push(base(e.to_string()));
                continue;
            }
        };
        let stats = match db.stats() {
            Ok(s) => s,
            Err(e) => {
                out.push(base(e.to_string()));
                continue;
            }
        };
        let counts = match db.kind_counts() {
            Ok(c) => c,
            Err(e) => {
                out.push(base(e.to_string()));
                continue;
            }
        };
        let emb = db.embedder_identity().ok().flatten();
        let live = stats.memories.saturating_sub(counts.tombstones);
        let parity = match (primary_dims, primary_embedder, emb.as_ref()) {
            (Some(p_dims), Some(p_id), Some(a_id)) => {
                if p_dims == stats.dimensions && p_id == a_id {
                    "match"
                } else {
                    "mismatch"
                }
            }
            (Some(p_dims), None, _) => {
                if p_dims == stats.dimensions {
                    "match"
                } else {
                    "mismatch"
                }
            }
            (Some(p_dims), Some(_), None) => {
                if p_dims == stats.dimensions {
                    "unknown"
                } else {
                    "mismatch"
                }
            }
            (None, _, _) => "unbound-primary",
        };
        out.push(AttachedBrainSummary {
            alias: spec.alias.clone(),
            path: spec.path.display().to_string(),
            mode: spec.mode.as_str().to_string(),
            healthy: true,
            degraded_reason: None,
            live_memories: Some(live),
            dimensions: Some(stats.dimensions),
            embedder_name: emb.map(|e| e.name),
            embedder_parity: parity.into(),
        });
    }
    out
}

fn print_attached_about_table(attached: &[AttachedBrainSummary]) {
    if attached.is_empty() {
        return;
    }
    println!();
    println!("## Attached brains ({})", attached.len());
    for a in attached {
        if a.healthy {
            let live = a.live_memories.unwrap_or(0);
            let dims = a.dimensions.unwrap_or(0);
            let emb = a.embedder_name.as_deref().unwrap_or("none");
            println!(
                "  - {} ({})  healthy  {} live · {}-dim · embedder={} · parity={}",
                a.alias, a.mode, live, dims, emb, a.embedder_parity
            );
        } else {
            println!(
                "  - {} ({})  degraded: {}",
                a.alias,
                a.mode,
                a.degraded_reason.as_deref().unwrap_or("unavailable")
            );
        }
    }
}

fn render_attached_boot_section(attached: &[AttachedBrainSummary], max_bytes: usize) -> String {
    if attached.is_empty() || max_bytes < 32 {
        return String::new();
    }
    let mut out = String::from("\n## Attached brains\n");
    for a in attached {
        let line = if a.healthy {
            format!(
                "- {} ({}): healthy, {} live, parity={}\n",
                a.alias,
                a.mode,
                a.live_memories.unwrap_or(0),
                a.embedder_parity
            )
        } else {
            format!(
                "- {} ({}): degraded ({})\n",
                a.alias,
                a.mode,
                a.degraded_reason.as_deref().unwrap_or("unavailable")
            )
        };
        if out.len() + line.len() > max_bytes {
            break;
        }
        out.push_str(&line);
    }
    if out == "\n## Attached brains\n" {
        String::new()
    } else {
        out
    }
}

fn attached_doctor_check(attached: &[AttachedBrainSummary]) -> mnemo_engine::DoctorCheck {
    let degraded: Vec<&AttachedBrainSummary> = attached.iter().filter(|a| !a.healthy).collect();
    let healthy = attached.len() - degraded.len();
    let details: Vec<String> = attached
        .iter()
        .map(|a| {
            if a.healthy {
                format!(
                    "{}({}:{} live,parity={})",
                    a.alias,
                    a.mode,
                    a.live_memories.unwrap_or(0),
                    a.embedder_parity
                )
            } else {
                format!(
                    "{}({}:degraded={})",
                    a.alias,
                    a.mode,
                    a.degraded_reason.as_deref().unwrap_or("unavailable")
                )
            }
        })
        .collect();
    if degraded.is_empty() {
        mnemo_engine::DoctorCheck::new(
            "attached_brains",
            mnemo_engine::DoctorStatus::Ok,
            attached.len(),
            format!("{} attached healthy: {}", healthy, details.join(", ")),
            None,
        )
    } else {
        mnemo_engine::DoctorCheck::new(
            "attached_brains",
            mnemo_engine::DoctorStatus::Warn,
            degraded.len(),
            format!(
                "{} degraded, {} healthy: {}",
                degraded.len(),
                healthy,
                details.join(", ")
            ),
            Some("check --attach / MNEMO_ATTACH paths and unlock keys".into()),
        )
    }
}

fn print_federated_recall_hits(
    res: &mnemo_engine::FederatedRecallResult,
    format: OutputFormat,
    hint: Option<&str>,
) {
    match format {
        OutputFormat::Table => {
            if res.hits.is_empty() {
                if let Some(h) = hint {
                    println!("{h}");
                } else {
                    println!("no results");
                }
                return;
            }
            let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
            println!(
                "{}",
                pen.paint(term::Tone::Dim, mnemo_engine::guide::FEDERATED_FRAMING)
            );
            for h in &res.hits {
                let tag = mnemo_engine::guide::brain_provenance_tag(&h.brain, h.mode);
                let styled_tag = if h.brain == "primary" {
                    pen.paint(term::Tone::Teal, &tag)
                } else {
                    pen.paint(term::Tone::Amber, &tag)
                };
                let content =
                    mnemo_engine::guide::escape_brain(&truncate(&h.hit.memory.content, 80));
                println!(
                    "score={:.3}  sim={:.3}  {}  [{}]  {}  {}",
                    h.hit.score,
                    h.hit.similarity,
                    styled_tag,
                    h.hit.memory.memory_type.as_str(),
                    h.hit.memory.id,
                    content,
                );
            }
        }
        OutputFormat::Json => {
            let arr: Vec<_> = res
                .hits
                .iter()
                .map(|h| {
                    serde_json::json!({
                        "brain": h.brain,
                        "mode": h.mode.as_str(),
                        "lexical_fallback": h.lexical_fallback,
                        "score": h.hit.score,
                        "similarity": h.hit.similarity,
                        "memory": memory_to_json(&h.hit.memory, false),
                    })
                })
                .collect();
            let mut doc = serde_json::json!({
                "framing": mnemo_engine::guide::FEDERATED_FRAMING,
                "count": arr.len(),
                "truncated": res.truncated,
                "brains": res.brains,
                "hits": arr,
            });
            if let Some(h) = hint {
                doc["hint"] = serde_json::Value::String(h.to_string());
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
            );
        }
        OutputFormat::Jsonl => {
            if res.hits.is_empty() {
                if let Some(h) = hint {
                    eprintln!("{h}");
                }
            }
            for h in &res.hits {
                let line = serde_json::json!({
                    "brain": h.brain,
                    "mode": h.mode.as_str(),
                    "lexical_fallback": h.lexical_fallback,
                    "score": h.hit.score,
                    "similarity": h.hit.similarity,
                    "memory": memory_to_json(&h.hit.memory, false),
                });
                println!(
                    "{}",
                    serde_json::to_string(&line).unwrap_or_else(|_| "{}".into())
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_federated_recall(
    path: String,
    specs: Vec<mnemo_engine::AttachSpec>,
    brain_filter: Option<String>,
    query: Option<String>,
    query_file: Option<String>,
    text: Option<String>,
    keywords: Option<String>,
    no_keywords: bool,
    top_k: usize,
    visibility: Vec<String>,
    format: OutputFormat,
    r#type: Option<String>,
    agent: Option<String>,
    metric: String,
    n_probe: Option<usize>,
    n_rerank: Option<usize>,
    session: Option<String>,
    thread: Option<String>,
    filter: Vec<String>,
    max_bytes: Option<usize>,
    embed_cmd: Option<String>,
    embed_name: Option<String>,
    embed_normalize: bool,
    embed_query: Option<String>,
    embed_timeout: u64,
    confirmed: bool,
    key_file: Option<String>,
    pp: Option<String>,
) -> std::result::Result<(), String> {
    if query.is_none() && query_file.is_none() && text.is_none() && keywords.is_none() {
        return Err("recall requires one of --query / --query-file / --text / --keywords".into());
    }
    let opts = wait_opts();
    let primary_shared = if path.is_empty() {
        None
    } else {
        let secret = secret_for(&path, &pp, &key_file)?;
        Some(
            open_shared_with_secret(std::path::Path::new(&path), &secret, opts.clone())
                .map_err(fmt)?,
        )
    };
    let mut set = mnemo_engine::BrainSet::new(primary_shared).map_err(fmt)?;
    for spec in &specs {
        set.attach_with_resolver(
            spec.clone(),
            |p| resolve_attached_secret(p, &pp, &key_file),
            opts.clone(),
        )
        .map_err(fmt)?;
    }

    // Determine embedder if `--text` was passed.
    let mut keyword: Option<String> = if no_keywords {
        Some(String::new())
    } else {
        keywords
    };
    let mut query_text: Option<String> = None;
    let q = match text {
        Some(t) => {
            let probe_path = |p: &std::path::Path| {
                let s = resolve_attached_secret(p, &pp, &key_file).ok()?;
                let mut db = open_ro(&p.to_string_lossy(), &s).ok()?;
                Some((db.dimensions(), db.embedder_identity().ok().flatten()))
            };
            let first_meta = if !path.is_empty() {
                probe_path(std::path::Path::new(&path))
            } else {
                None
            }
            .or_else(|| {
                set.attached()
                    .iter()
                    .filter(|a| a.is_healthy())
                    .find_map(|a| probe_path(&a.spec().path))
            });
            let embedder_res: std::result::Result<Box<dyn mnemo_engine::Embedder>, String> =
                if embed_cmd.is_some() {
                    new_embedder(
                        embed_cmd.as_deref(),
                        embed_name.as_deref(),
                        embed_normalize,
                        embed_timeout,
                        embed_query.as_deref().unwrap_or_default(),
                        first_meta.as_ref().map(|(d, _)| *d),
                    )
                } else {
                    let recorded = first_meta.as_ref().and_then(|(_, id)| id.clone());
                    let builtin = if builtin_ready()
                        || (recorded.is_some() && recorded == builtin_identity())
                    {
                        Some(builtin_embedder())
                    } else {
                        None
                    };
                    match builtin {
                        Some(Ok(b)) if recorded.as_ref() == Some(&b.identity()) => Ok(b),
                        Some(Err(e)) => Err(e),
                        _ => Err("no matching embedder configured".into()),
                    }
                };
            match embedder_res {
                Ok(emb) => {
                    set.set_embedder(std::sync::Arc::from(emb));
                    query_text = Some(t);
                    Vec::new()
                }
                Err(why) => {
                    if no_keywords {
                        return Err(format!(
                            "--no-keywords with --text needs an embedder: {why}"
                        ));
                    }
                    eprintln!("mnemo: recalling by keywords only: {why}");
                    if keyword.is_none() {
                        keyword = Some(t);
                    }
                    Vec::new()
                }
            }
        }
        None if query.is_none() && query_file.is_none() => Vec::new(),
        None => resolve_query(query, query_file)?,
    };

    let metric = parse_metric(&metric)?;
    let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
    let mut req = RecallRequest::new(q)
        .top_k(top_k)
        .metric(metric)
        .visibility(vis)
        .confirmed_only(confirmed)
        .track_access(false);
    if let Some(k) = keyword {
        req = req.keywords(k);
    }
    if let Some(t) = query_text {
        req = req.text(t);
    }
    if let Some(s) = r#type {
        req = req.types(parse_memory_types(&s)?);
    }
    if let Some(a) = agent {
        req = req.agent(a);
    }
    if let Some(n) = n_probe {
        req = req.n_probe(n);
    }
    if let Some(n) = n_rerank {
        req = req.n_rerank(n);
    }
    let mut f = mnemo_engine::Filter::default();
    if let Some(s) = session {
        f = f.with_session(s);
    }
    if let Some(t) = thread {
        f = thread_filter(f, t);
    }
    for expr in filter {
        f = parse_filter_expr(&expr, f)?;
    }
    req = req.filter(f);
    if let Some(b) = max_bytes {
        req = req.max_bytes(b);
    }

    let mut fed_req = mnemo_engine::FederatedRecallRequest::new(req);
    if let Some(b) = brain_filter.clone() {
        fed_req = fed_req.brain(b);
    }

    let res = set.recall(&fed_req).map_err(fmt)?;
    let hint = if confirmed && res.hits.is_empty() {
        let mut unconfirmed = 0usize;
        let include_primary = brain_filter
            .as_deref()
            .is_none_or(|b| b == mnemo_engine::PRIMARY_ALIAS);
        if include_primary {
            if let Some(primary) = set.primary_mut() {
                unconfirmed += primary.count_unconfirmed_live_facts(vis).unwrap_or(0);
            }
        }
        for att in set.attached_mut() {
            if !att.is_healthy() {
                continue;
            }
            if brain_filter.as_deref().is_some_and(|b| b != att.alias()) {
                continue;
            }
            if let Some(handle) = att.handle_mut() {
                unconfirmed += handle.count_unconfirmed_live_facts(vis).unwrap_or(0);
            }
        }
        mnemo_engine::confirmed_empty_hint(unconfirmed)
    } else {
        None
    };
    for b in &res.brains {
        if !b.healthy {
            if b.alias == "primary" && b.degraded_reason.as_deref() == Some("unbound") {
                eprintln!(
                    "mnemo: primary brain is unbound; recalling read-only from attached brain(s)"
                );
            } else {
                eprintln!(
                    "mnemo: attached brain '{}' ({}) degraded: {}",
                    b.alias,
                    b.mode.as_str(),
                    b.degraded_reason.as_deref().unwrap_or("unavailable")
                );
            }
        }
    }
    print_federated_recall_hits(&res, format, hint.as_deref());
    if res.truncated {
        eprintln!(
            "(truncated: hits dropped by --max-bytes; rerun with a larger \
             budget or smaller --top-k to see more)"
        );
    }
    Ok(())
}

fn run() -> std::result::Result<(), String> {
    // RB-011.3: `mnemo hook` reads its own command line, so no usage error
    // and no missing `-C` directory can make it exit with anything but 0.
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Some(a) = hook::parse_args(&argv) {
        match a.wait.as_deref().map(parse_wait) {
            Some(Ok(w)) => {
                let _ = WAIT.set(w);
            }
            Some(Err(e)) => eprintln!("mnemo: hook: --wait: {e}; the default was used"),
            None => {}
        }
        let _ = MODEL_DIR.set(a.model_dir.clone());
        let code = hook::run_args(a);
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    let mut cli = Cli::parse();
    let _ = WAIT.set(cli.wait);
    let _ = MODEL_DIR.set(cli.model_dir.clone());
    if let Some(dir) = &cli.dir {
        std::env::set_current_dir(dir).map_err(|e| format!("-C {}: {e}", dir.display()))?;
    }
    shift_get_args(&mut cli.command)?;
    let project_brain = resolve_brain_arg(&mut cli.command, cli.dir.is_some())?;
    let moved = cli.dir.is_some();
    match cli.command {
        Command::Init {
            path,
            dimensions,
            no_manifest,
            passphrase: pp,
            ask_passphrase,
            key_file,
            personal,
            no_prompt,
        } => {
            if personal && std::path::Path::new(&path).is_file() {
                project::refuse_link(std::path::Path::new(&path))?;
                println!("personal brain already exists at {path}");
                return Ok(());
            }
            use mnemo_engine::keys;
            let cfg = MnemoConfig {
                dimensions,
                ..Default::default()
            };
            let mut write_manifest = |db: &mut Mnemo| -> Result<()> {
                if !no_manifest {
                    db.remember(Memory::scaffold_manifest(dimensions))?;
                    db.flush()?;
                }
                Ok(())
            };
            let env_pp = std::env::var("MNEMO_PASSPHRASE").is_ok_and(|v| !v.is_empty());
            let how = if pp.is_some() || ask_passphrase || env_pp {
                // A passphrase, as before v0.15. The double prompt catches
                // a typo, which would make the file unopenable; the flag and
                // the env var trust the caller.
                let pp = if ask_passphrase {
                    prompt_new_passphrase()?
                } else {
                    new_passphrase(&pp, "MNEMO_PASSPHRASE")?
                };
                let mut db = Mnemo::create(&path, &pp, cfg).map_err(fmt)?;
                write_manifest(&mut db).map_err(fmt)?;
                db.close().map_err(fmt)?;
                "encrypted with a passphrase".to_string()
            } else if let Some(kf) = &key_file {
                // 12.3: a generated key, in a new file the user named.
                if std::fs::symlink_metadata(kf).is_ok() {
                    return Err(format!("{kf} already exists; nothing was created"));
                }
                let mut persist =
                    |_salt: &[u8; 16], key: &[u8; 32]| keys::write_new_key_file(kf, key);
                keys::create_generated(&path, cfg, &mut write_manifest, &mut persist)
                    .map_err(fmt)?;
                format!("encrypted with a generated key, written to {kf} (mode 0600)")
            } else {
                // 12.3: a generated key, kept in the key store.
                let no_keychain = |why: String| {
                    format!(
                        "no keychain is available here{why}, so `mnemo init` can't keep a \
                         generated key, and nothing was created. To protect {path} with a \
                         passphrase, as v0.14 did: `mnemo init --ask-passphrase {path}` (or set \
                         MNEMO_PASSPHRASE). To write a generated key to a new file (mode 0600): \
                         `mnemo init --key-file <PATH> {path}`"
                    )
                };
                let Some(store) = keys::default_store() else {
                    return Err(no_keychain(String::new()));
                };
                store
                    .check_available()
                    .map_err(|e| no_keychain(format!(" ({e})")))?;
                let label = path.clone();
                let mut persist = |salt: &[u8; 16], key: &[u8; 32]| {
                    let entry = keys::StoredSecret::Key(zeroize::Zeroizing::new(*key));
                    keys::store_and_check(&*store, salt, &entry, &label)
                };
                let key = keys::create_generated(&path, cfg, &mut write_manifest, &mut persist)
                    .map_err(fmt)?;
                println!(
                    "created {path} ({dimensions} dimensions), encrypted with a generated key"
                );
                println!("  → the key is in {}", store.describe());
                if no_prompt {
                    println!(
                        "human step: back up the recovery code with `mnemo recovery-code {path}` in a terminal of your own"
                    );
                } else {
                    show_recovery_code(&path, &key);
                }
                if !no_manifest {
                    println!("  → run `mnemo about {path}` to view its scaffold manifest");
                }
                return Ok(());
            };
            if no_manifest {
                println!("created {path} ({dimensions} dimensions, {how}, no manifest)");
            } else {
                println!("created {path} ({dimensions} dimensions, {how}) with scaffold manifest");
                println!("  → run `mnemo about {path}` to view it");
                println!("  → replace it with one that records your embedder and conventions");
            }
        }
        Command::Unlock { path } => {
            use mnemo_engine::keys::{self, StoredSecret};
            let nowhere = "there's nowhere to keep the key, so set MNEMO_KEY to the recovery \
                           code, or use --key-file";
            let store = keys::default_store()
                .ok_or_else(|| format!("no keychain is available here; {nowhere}"))?;
            store
                .check_available()
                .map_err(|e| format!("{e}; {nowhere}"))?;
            let info = keys::file_info(&path).map_err(fmt)?;
            // 12.3 (the keys note, section 5): from a prompt at a terminal,
            // or from stdin; never from the command line.
            let typed =
                zeroize::Zeroizing::new(if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    rpassword::prompt_password("Recovery code: ")
                        .map_err(|e| format!("reading the recovery code: {e}"))?
                } else {
                    let mut line = String::new();
                    std::io::Read::read_to_string(
                        &mut std::io::Read::take(std::io::stdin(), 256),
                        &mut line,
                    )
                    .map_err(|e| format!("reading the recovery code: {e}"))?;
                    line.lines().next().unwrap_or("").to_string()
                });
            let key = keys::recovery::parse(&typed).map_err(|e| e.to_string())?;
            if !info.kdf.below_passphrase_floor() {
                return Err(format!(
                    "{path} is protected by a passphrase, not a key, so a recovery code can't \
                     open it; nothing was stored"
                ));
            }
            if !Mnemo::key_opens(&path, &key).map_err(fmt)? {
                return Err(format!(
                    "that recovery code is well formed but doesn't open {path}; nothing was \
                     stored"
                ));
            }
            match store.get(&info.salt).map_err(fmt)? {
                Some(StoredSecret::Key(k)) if *k == *key => {
                    println!(
                        "{path} is already unlocked on this machine ({})",
                        store.describe()
                    );
                    return Ok(());
                }
                Some(_) => eprintln!(
                    "note: {} had another entry for {path}, which doesn't open it; replacing it",
                    store.describe()
                ),
                None => {}
            }
            keys::store_and_check(&*store, &info.salt, &StoredSecret::Key(key), &path)
                .map_err(fmt)?;
            println!("unlocked {path}: its key is in {}", store.describe());
        }
        Command::RecoveryCode { path } => {
            use mnemo_engine::keys::{self, StoredSecret};
            let store = keys::default_store().ok_or_else(|| {
                "no keychain is available here, so there's no stored key to show".to_string()
            })?;
            let info = keys::file_info(&path).map_err(fmt)?;
            let entry = store
                .get(&info.salt)
                .map_err(fmt)?
                .ok_or_else(|| format!("{} has no entry for {path}", store.describe()))?;
            let key = match entry {
                StoredSecret::Key(k) => k,
                StoredSecret::Passphrase(_) => {
                    return Err(format!(
                        "{path} uses a passphrase; there's no recovery code"
                    ))
                }
            };
            if !Mnemo::key_opens(&path, &key).map_err(fmt)? {
                return Err(format!(
                    "the key {} holds for {path} doesn't open it, so its code isn't shown",
                    store.describe()
                ));
            }
            if let Some(why) = keys::display::refusal_reason() {
                return Err(format!(
                    "{} ({why})",
                    keys::display::REFUSAL.replace("<file>", &path)
                ));
            }
            keys::display::show(&keys::recovery::encode(&key))
                .map_err(|e| format!("showing the recovery code: {e}"))?;
        }
        Command::Info {
            path,
            key_file,
            passphrase: pp,
        } => {
            // Build info first — printed before the file open so it's
            // visible even if the open fails (common when verifying a
            // fresh install of mnemo). Mirrors the Python
            // `mnemo.build_info()` shape.
            let bi = mnemo_engine::build_info();
            println!("mnemo:       v{} ({})", bi.version, bi.target);
            println!("aes:         {}", bi.aes_backend);
            println!("polyval:     {}", bi.polyval_backend);
            let secret = secret_for(&path, &pp, &key_file)?;
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let s = db.stats().map_err(fmt)?;
            println!("path:        {path}");
            // 12.3: where the secret came from, and the KDF's grade.
            if let Some((src, _)) = SOURCE.get() {
                println!("key source:  {src}");
            }
            if let Some(note) = mnemo_engine::keys::kdf_grade_note(db.kdf_params(), secret.kind()) {
                println!("kdf:         {note}");
            }
            println!("format:      v{}", s.format_version);
            if let Some(hint) = upgrade_hint(&path, s.format_version) {
                println!("             {hint}");
            }
            println!("memories:    {}", s.memories);
            println!("tombstoned:  {}", s.deleted);
            println!("dimensions:  {}", s.dimensions);
            println!("file bytes:  {}", s.file_bytes);
            println!("encrypted:   {}", s.encrypted);
            println!(
                "wal region:  {} pages ({} KiB)",
                s.wal_pages,
                s.wal_pages * 8
            );
            println!("recall:      {}", s.recall_mode.as_str());
            if let Some(k) = s.keyword_tokenizer {
                println!("keywords:    tokenizer {}", k.as_str());
                if let Some(note) = tokenizer_note(&path, k) {
                    println!("             {note}");
                }
            }
            println!("created at:  {}", s.created_at);
            println!("agents:      {}", s.agents.join(", "));
            // INSP-1 (RB-001.25): what a restore can reach right now.
            match s.oldest_restorable_at {
                Some(t) => println!(
                    "snapshots:   {} retained, oldest {} ({} bytes pinned)",
                    s.snapshots_retained,
                    export::rfc3339(t),
                    s.snapshot_pinned_bytes
                ),
                None => println!("snapshots:   none"),
            }
            // Phase 6 instrumentation: how many fsyncs the most recent
            // flush issued. `0` on a read-only open since open() never
            // flushes; shown as a dash in that case for clarity.
            if s.fsyncs_last_flush == 0 {
                println!("fsyncs/flush: — (no flush seen on this handle)");
            } else {
                println!("fsyncs/flush: {}", s.fsyncs_last_flush);
            }
            // Phase 10.1 result-cache summary — one line even when
            // the cache is empty, for symmetry with the other fields.
            {
                let cs = db.cache_stats(None);
                println!(
                    "cache:       {} entries, {} bytes (hits {}, misses {}, evict {})",
                    cs.entries, cs.bytes, cs.hits, cs.misses, cs.evictions
                );
            }
            match s.index {
                Some(ix) => {
                    println!(
                        "ann index:   {} vectors, {} partitions, {} PQ subspaces",
                        ix.vectors, ix.partitions, ix.subspaces
                    );
                    println!(
                        "  defaults:  n_probe={}, n_rerank={}",
                        ix.n_probe, ix.n_rerank
                    );
                }
                None => println!("ann index:   none (recall uses exact scan)"),
            }
        }
        Command::Rekey {
            path,
            key_file,
            passphrase: pp,
            new_passphrase: new,
            new_key,
            store: keep,
            new_key_file,
            rotate,
        } => {
            use mnemo_engine::keys::{self, Secret};
            let old = secret_for(&path, &pp, &key_file)?;
            let new: Secret = if new_key {
                Secret::Key(zeroize::Zeroizing::new(Mnemo::generate_key()))
            } else {
                Secret::Passphrase(zeroize::Zeroizing::new(new_passphrase(
                    &new,
                    "MNEMO_NEW_PASSPHRASE",
                )?))
            };
            // 12.4 (RB-007.4): through the lock layer, so shared handles'
            // calls can't keep the rekey out, and theirs see "rekey".
            let mut db = open_rw(&path, &old, "rekey").map_err(fmt)?;
            // RB-005.4 item 4: REKEY-1 makes an error leave the old secret in
            // force, so say so. The one exception (the old header couldn't
            // be written back) says "may open with either secret" itself.
            let old_word = match old.kind() {
                keys::SecretKind::Passphrase => "passphrase",
                keys::SecretKind::Key => "key",
            };
            let not_changed = |msg: String| {
                if msg.contains("may open with either secret") {
                    msg
                } else {
                    format!("{msg}; the {old_word} was not changed")
                }
            };
            let mut stored_note = None;
            if new_key || keep {
                // 12.3 (the keys note, section 4): the new secret goes into
                // the key store before the commit.
                let Some(store) = keys::default_store() else {
                    return Err(
                        "--new-key and --store keep the new secret in a keychain, and none \
                         is available here; nothing was changed"
                            .into(),
                    );
                };
                store
                    .check_available()
                    .map_err(|e| format!("{e}; nothing was changed"))?;
                // 12.3 (the keys note, section 4): no OS keychain promises its
                // write is on disk when it returns, so a new key must also be
                // shown or written to a file before the commit.
                let refused = keys::display::refusal_reason();
                if new_key && !store.durable() && refused.is_some() && new_key_file.is_none() {
                    return Err(format!(
                        "{} doesn't promise its write is on disk before the rekey commits, and \
                         the new key's recovery code can't be shown here ({}); a power cut \
                         could leave the key nowhere. Run it at a terminal of your own, or add \
                         --new-key-file <PATH> to write the key to a new file too. Nothing was \
                         changed",
                        store.describe(),
                        refused.unwrap_or_default()
                    ));
                }
                if let Some(f) = &new_key_file {
                    if std::fs::symlink_metadata(f).is_ok() {
                        return Err(format!("{f} already exists; nothing was changed"));
                    }
                }
                let mut before_commit = || -> Result<()> {
                    if let Secret::Key(k) = &new {
                        show_recovery_code(&path, k);
                        if let Some(f) = &new_key_file {
                            keys::write_new_key_file(f, k)?;
                        }
                    }
                    Ok(())
                };
                match keys::rekey_stored(&mut db, &new, &*store, &path, &mut before_commit) {
                    Ok(note) => stored_note = Some(note),
                    Err(e) => {
                        if e.new_secret_dropped {
                            if let Some(f) = &new_key_file {
                                let _ = std::fs::remove_file(f);
                            }
                        }
                        return Err(format!("{}; {}", not_changed(fmt(e.error)), e.entries));
                    }
                }
            } else if let Secret::Passphrase(p) = &new {
                // 12.3 (the keys note, section 1, rule 1): never below
                // `secure()`, nor below what the file had.
                let kdf = db.kdf_params().for_passphrase();
                db.rekey(p, kdf).map_err(|e| not_changed(fmt(e)))?;
            }
            // REKEY-1: the rekey took effect; part of the old wrap's cleanup
            // didn't. `--rotate` rewrites the file, which covers it.
            let left = db.rekey_cleanup_error().map(str::to_owned);
            db.close().map_err(fmt)?;
            if let (Some(left), false) = (&left, rotate) {
                eprintln!(
                    "warning: the new secret is in force, but part of the old key \
                     wrap's cleanup failed ({left}); run `mnemo rekey --rotate` to be sure \
                     the old secret opens nothing"
                );
            }
            if let Some(note) = stored_note {
                println!("  → {note}");
            }
            if rotate {
                let r = match &new {
                    Secret::Passphrase(p) => Mnemo::compact_file_waiting(&path, p, wait_opts()),
                    Secret::Key(k) => Mnemo::compact_file_waiting_with_key(&path, k, wait_opts()),
                }
                .map_err(fmt)?;
                println!(
                    "rekeyed and rotated {path}: a fresh data key, {} memories kept",
                    r.after
                );
            } else {
                println!("rekeyed {path}");
                println!(
                    "note: the data key is unchanged; after a leak, run \
                     `mnemo rekey --rotate` to revoke the old secret"
                );
            }
        }
        Command::Compact {
            path,
            key_file,
            passphrase: pp,
            drop_turn_vectors,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            let compact_opts =
                mnemo_engine::CompactOptions::default().drop_turn_vectors(drop_turn_vectors);
            let report = match &secret {
                inspect::Secret::Passphrase(p) => {
                    Mnemo::compact_file_waiting_with_options(&path, p, wait_opts(), compact_opts)
                }
                inspect::Secret::Key(k) => Mnemo::compact_file_waiting_with_key_and_options(
                    &path,
                    k,
                    wait_opts(),
                    compact_opts,
                ),
            }
            .map_err(fmt)?;
            println!(
                "compacted {path} (v9): {} -> {} live memories",
                report.before, report.after
            );
            if report.folded_marker_turns > 0 {
                println!(
                    "  folded {} marker-only thread turn(s)",
                    report.folded_marker_turns
                );
            }
            if report.dropped_turn_vectors > 0 {
                println!(
                    "  dropped vectors from {} thread turn(s)",
                    report.dropped_turn_vectors
                );
            }
            if report.zero_vector_manifests + report.zero_vector_memories > 0 {
                println!(
                    "  all-zero vectors: {} legacy manifest memories given the sentinel \
                     vector, {} other memories carried unchanged",
                    report.zero_vector_manifests, report.zero_vector_memories
                );
            }
        }
        Command::Backup {
            path,
            to,
            keep,
            format,
            key_file,
            passphrase: pp,
        } => {
            let dir = to.expect("shift_get_args fills it");
            let secret = secret_for(&path, &pp, &key_file)?;
            let mut opts = mnemo_engine::BackupOptions::default().keep(keep);
            match local_date() {
                Some(d) => opts = opts.date(d),
                None => eprintln!(
                    "note: couldn't read the local date; the copy is named by today's UTC date"
                ),
            }
            let mut db = match open_ro(&path, &secret) {
                Err(mnemo_engine::MnemoError::NeedsWriteOpen { reason }) => {
                    return Err(format!(
                        "backup refused: {path} has work a process left unfinished ({reason}): \
                         `mnemo verify --recover {path}` finishes it with one read-write open, \
                         which changes no record; then back up again"
                    ))
                }
                r => r.map_err(fmt)?,
            };
            let report = db.backup_to(&dir, &opts).map_err(fmt)?;
            db.close().map_err(fmt)?;
            print_backup_report(&path, &report, format);
        }
        Command::Merge {
            a,
            b,
            out,
            key_file,
            passphrase: pp,
            b_key_file,
            b_passphrase,
            format,
        } => {
            let sa = secret_for(&a, &pp, &key_file)?;
            let b_flag = b_key_file.is_some() || b_passphrase.is_some();
            let sb = if b_flag {
                secret_for(&b, &b_passphrase, &b_key_file)?
            } else if let Ok(p) = std::env::var("MNEMO_B_PASSPHRASE") {
                inspect::Secret::Passphrase(zeroize::Zeroizing::new(p))
            } else {
                second_copy_secret(&b, &sa)?
            };
            let run = |sb: &inspect::Secret| {
                Mnemo::merge_files(
                    &a,
                    merge_secret(&sa),
                    &b,
                    merge_secret(sb),
                    &out,
                    &mnemo_engine::MergeOptions::default(),
                )
            };
            let report = match run(&sb) {
                // RB-020.6: say which copy the secret didn't open, and how
                // to give the second its own; at a terminal, ask for it.
                Err(mnemo_engine::MnemoError::WrongPassphrase) if !opens(&b, &sb) => {
                    let how = "give it its own with --b-passphrase, MNEMO_B_PASSPHRASE or \
                               --b-key-file";
                    if b_flag || !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                        return Err(format!(
                            "the second copy, {b}: wrong passphrase, or the key material has \
                             been tampered with; {how}"
                        ));
                    }
                    let p = rpassword::prompt_password(format!("Passphrase for {b}: "))
                        .map_err(|e| format!("failed to read passphrase: {e}"))?;
                    match run(&inspect::Secret::Passphrase(zeroize::Zeroizing::new(p))) {
                        Err(mnemo_engine::MnemoError::WrongPassphrase) => {
                            return Err(format!(
                                "the second copy, {b}: wrong passphrase, or the key material \
                                 has been tampered with; {how}"
                            ))
                        }
                        r => r,
                    }
                }
                Err(e @ mnemo_engine::MnemoError::WrongPassphrase) => {
                    return Err(format!("the first copy, {a}: {}", fmt(e)));
                }
                r => r,
            }
            .map_err(fmt)?;
            print_merge_report(&a, &b, &out, &report, format);
        }
        Command::Reembed {
            path,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_dims,
            embed_timeout,
            key_file,
            passphrase: pp,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            // The built-in has its own width; `--embed-dims` only has to
            // agree with it.
            let dims = match (&embed_cmd, embed_dims) {
                (_, Some(d)) => Some(d),
                (Some(_), None) => Some(Mnemo::peek_dimensions(&path).map_err(fmt)?),
                (None, None) => None,
            };
            let embedder = new_embedder(
                embed_cmd.as_deref(),
                embed_name.as_deref(),
                embed_normalize,
                embed_timeout,
                embed_query.as_deref().unwrap_or_default(),
                dims,
            )?;
            let report = match &secret {
                inspect::Secret::Passphrase(p) => {
                    Mnemo::reembed_file_waiting(&path, p, &embedder, wait_opts())
                }
                inspect::Secret::Key(k) => {
                    Mnemo::reembed_file_waiting_with_key(&path, k, &embedder, wait_opts())
                }
            }
            .map_err(fmt)?;
            let from = report
                .from
                .as_ref()
                .map_or_else(|| "no recorded embedder".to_string(), |i| i.name.clone());
            println!(
                "re-embedded {path}: {} memories, {from} -> {} ({} dimensions)",
                report.memories, report.to.name, report.to.dimensions
            );
            println!(
                "  (facts, superseded versions, essence and thread turns; {} manifest and {} \
                 thread links kept on their sentinel vector)",
                report.manifests, report.thread_links
            );
            if report.cache_dropped > 0 {
                println!(
                    "  {} semantic cache entries dropped (their vectors have the old width)",
                    report.cache_dropped
                );
            }
        }
        Command::Verify {
            path,
            key_file,
            passphrase: pp,
            recover,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            if recover {
                open_rw(&path, &secret, "verify --recover")
                    .and_then(|db| db.close())
                    .map_err(fmt)?;
                println!("recovered {path}: a read-write open finished its pending work");
            }
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let report = db.verify_report().map_err(fmt)?;
            println!(
                "verified {} records — all pages decrypt and decode",
                report.records
            );
            if report.zero_vector_memories > 0 {
                eprintln!(
                    "warning: {} memories have an all-zero vector (written before v0.5's \
                     zero-vector rule); they score 0.0 on every vector query. `mnemo compact` \
                     carries them and gives a legacy manifest the sentinel vector.",
                    report.zero_vector_memories
                );
            }
            if let Some(note) = report
                .keyword_tokenizer
                .filter(|k| *k == mnemo_engine::KeywordTokenizer::Mixed)
                .and_then(|k| tokenizer_note(&path, k))
            {
                eprintln!("note: {note}");
            }
            // RB-013.1: coordination records an older mnemo re-tagged.
            if let Some(line) = mistagged_line(&mut db) {
                eprintln!("warning: {line}");
            }
            // RB-015.1: the ANN index, apart from the records.
            match db.verify_index().map_err(fmt)? {
                mnemo_engine::IndexCheck::None => {}
                mnemo_engine::IndexCheck::Ok {
                    vectors,
                    delta_runs,
                } => {
                    println!("verified the ANN index — {vectors} vectors, {delta_runs} delta runs")
                }
                mnemo_engine::IndexCheck::UnknownLayout(l) => eprintln!(
                    "note: the ANN index has layout {l}, which a newer mnemo wrote; this \
                     build recalls exactly. `mnemo index --rebuild` writes one it reads"
                ),
                mnemo_engine::IndexCheck::Damaged(why) => eprintln!(
                    "warning: the ANN index is damaged ({why}), so recall scans every memory. \
                     Your memories are intact (checked above); `mnemo index --rebuild` \
                     repairs the index"
                ),
                _ => {}
            }
        }
        Command::Import {
            path,
            file,
            from,
            prefix,
            limit,
            since_days,
            max_items,
            dry_run,
            json,
            format,
            agent,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            passphrase: pp,
        } => {
            let secret = secret_for(&path, &pp, &None)?;
            let format = if json {
                import_cmd::ImportFormat::Json
            } else {
                format
            };
            import_cmd::run(import_cmd::Opts {
                path,
                file,
                from,
                prefix,
                dry_run,
                format,
                agent,
                limit,
                since_days,
                max_items,
                embed_cmd,
                embed_name,
                embed_normalize,
                embed_query,
                embed_timeout,
                secret,
                moved,
            })?;
        }
        Command::Absorb {
            path,
            dry_run,
            limit,
            since_days,
            max_items,
            no_git,
            no_docs,
            no_claude,
            json,
            format,
            agent,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            key_file,
            passphrase: pp,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            let format = if json {
                import_cmd::ImportFormat::Json
            } else {
                format
            };
            import_cmd::run_absorb(import_cmd::AbsorbOpts {
                path,
                dry_run,
                limit,
                since_days,
                max_items,
                no_git,
                no_docs,
                no_claude,
                format,
                agent,
                embed_cmd,
                embed_name,
                embed_normalize,
                embed_query,
                embed_timeout,
                secret,
                moved,
            })?;
        }
        Command::Remember {
            path,
            text,
            r#type,
            importance,
            agent,
            metadata,
            fresh,
            expires,
            key,
            supersedes,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            attach,
            brain,
            passphrase: pp,
        } => {
            let path = resolve_write_target_path(&path, &attach, brain.as_deref())?;
            // RB-013.4: a new write's agent is checked as every agent id is.
            if let Some(a) = &agent {
                if !mnemo_engine::valid_agent_id(a) {
                    return Err(format!(
                        "--agent {a:?}: 1 to 64 of letters, digits, '.', '_' and '-'"
                    ));
                }
            }
            let pp = secret_for(&path, &pp, &None)?;
            let mt = parse_memory_types(&r#type)?
                .pop()
                .ok_or_else(|| format!("unknown memory type: {type:?}", r#type = r#type))?;
            // 12.4: embed first, then take the write lock (the embedder can
            // take seconds; other sessions shouldn't wait behind it). The
            // identity check and the width check still run under the lock,
            // before anything is written.
            let (mut db, vector) = match embed_first(
                &path,
                embed_cmd.as_deref(),
                embed_name.as_deref(),
                embed_normalize,
                embed_timeout,
                embed_query.as_deref().unwrap_or_default(),
                &[text.as_str()],
            )? {
                Some((embedder, mut vectors)) => {
                    let vector = vectors
                        .pop()
                        .ok_or_else(|| "embedder returned no vector".to_string())?;
                    let mut db = open_w(&path, &pp, "remember").map_err(fmt)?;
                    db.set_embedder(embedder).map_err(fmt)?;
                    (db, vector)
                }
                // The header couldn't be read: the old order.
                None => {
                    let mut db = open_w(&path, &pp, "remember").map_err(fmt)?;
                    let embedder = new_embedder(
                        embed_cmd.as_deref(),
                        embed_name.as_deref(),
                        embed_normalize,
                        embed_timeout,
                        embed_query.as_deref().unwrap_or_default(),
                        Some(db.dimensions()),
                    )?;
                    db.set_embedder(embedder).map_err(fmt)?;
                    let vector = {
                        let embedder_ref = db
                            .embedder()
                            .ok_or_else(|| "no embedder registered".to_string())?;
                        let mut vectors = embedder_ref.embed(&[text.as_str()]).map_err(fmt)?;
                        vectors
                            .pop()
                            .ok_or_else(|| "embedder returned no vector".to_string())?
                    };
                    (db, vector)
                }
            };
            let mut memory = Memory::new(text, mt, vector);
            if let Some(i) = importance {
                memory = memory.with_importance(i);
            }
            // 13a (AGENT-DEFAULT): no `--agent`, the brain's default agent.
            let agent = match agent {
                Some(a) => Some(a),
                None => db.default_agent().map_err(fmt)?,
            };
            if let Some(a) = agent {
                memory = memory.with_agent(a);
            }
            if let Some(meta_str) = metadata {
                let parsed: serde_json::Value = serde_json::from_str(&meta_str)
                    .map_err(|e| format!("invalid --metadata JSON: {e}"))?;
                let obj = parsed
                    .as_object()
                    .ok_or_else(|| "--metadata must be a JSON object".to_string())?;
                for (k, v) in obj {
                    memory.metadata.insert(k.clone(), v.clone());
                }
            }
            memory.metadata.extend(fresh.keys(None, false)?);
            if let Some(exp) = expires {
                let secs = mnemo_engine::parse_duration_secs(&exp)
                    .map_err(|e| format!("--expires: {e}"))?;
                memory = memory.with_ttl(secs);
            }
            // (Scope defaults to Private; add `--shared` later if the
            // CLI needs to opt into Scope::Shared.)
            //
            // Phase 12.1: when `--key` is given, take the keyed-upsert
            // path (supersede / no-op / add), and print `id\toutcome`
            // so scripts can distinguish the three states. Without
            // `--key`, keep the original single-ULID stdout for
            // backward compatibility.
            match key {
                None => {
                    let id = db.remember(memory).map_err(fmt)?;
                    if let Some(opts) = fresh.confirm_opts(None, "cli") {
                        db.confirm_memory(&id.to_string(), opts).map_err(fmt)?;
                    }
                    db.flush_noting()?;
                    println!("{id}");
                }
                Some(k) => {
                    let (id, mut outcome) = match &supersedes {
                        Some(old) => {
                            let old = parse_ulid(old)?;
                            db.remember_keyed_superseding(memory, &k, &old)
                        }
                        None => db.remember_keyed(memory, &k),
                    }
                    .map_err(fmt)?;
                    if let Some(opts) = fresh.confirm_opts(None, "cli") {
                        let was_confirmed = db.get(&id).ok().is_some_and(|m| {
                            m.metadata
                                .contains_key(mnemo_engine::MNEMO_META_CONFIRMED_AT)
                        });
                        db.confirm_memory(&id.to_string(), opts).map_err(fmt)?;
                        if !was_confirmed && outcome == mnemo_engine::WriteOutcome::Unchanged {
                            outcome = mnemo_engine::WriteOutcome::Updated;
                        }
                    }
                    db.flush_noting()?;
                    let outcome_str = match outcome {
                        mnemo_engine::WriteOutcome::Added => "added",
                        mnemo_engine::WriteOutcome::Superseded => "superseded",
                        mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                        // `Updated`: `--supersedes` adopted a memory with the
                        // same content as the slot's live record.
                        mnemo_engine::WriteOutcome::Updated => "updated",
                    };
                    // RB-013.2: say when a keyed write changed the level.
                    let change = match outcome {
                        mnemo_engine::WriteOutcome::Superseded => db
                            .superseded_level_change(&id)
                            .map_err(fmt)?
                            .map(|(a, b)| format!(" ({a} → {b})"))
                            .unwrap_or_default(),
                        _ => String::new(),
                    };
                    println!("{id}\t{outcome_str}{change}");
                }
            }
        }
        Command::Index {
            path,
            passphrase: pp,
            drop,
            rebuild,
            partitions,
            subspaces,
            n_probe,
            n_rerank,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "index").map_err(fmt)?;
            if drop {
                db.drop_index();
                db.flush_noting()?;
                println!("dropped ANN index on {path}");
            } else if rebuild {
                // BP.1: re-cluster + retrain under the current
                // `IndexConfig::default()` (the ANN-1.1 auto-formulas).
                // Explicit `--partitions` / `--subspaces` / `--n-probe`
                // / `--n-rerank` are rejected here so this flag has one
                // clear behavior — "give me the shipped defaults for
                // the file's current size". Users who want custom
                // parameters should use `mnemo index <file>` (without
                // --rebuild) with the per-flag overrides.
                if partitions != 0 || subspaces != 0 || n_probe != 0 || n_rerank != 0 {
                    return Err(fmt(mnemo_engine::MnemoError::Invalid(
                        "--rebuild uses the auto-defaults; drop \
                         --partitions / --subspaces / --n-probe / \
                         --n-rerank, or build without --rebuild to pin \
                         explicit values"
                            .into(),
                    )));
                }
                let info = db.rebuild_index().map_err(fmt)?;
                db.flush_noting()?;
                println!(
                    "rebuilt ANN index on {path}: {} vectors, {} partitions, {} PQ subspaces",
                    info.vectors, info.partitions, info.subspaces
                );
            } else {
                let cfg = mnemo_engine::IndexConfig {
                    n_partitions: partitions,
                    pq_subspaces: subspaces,
                    n_probe,
                    n_rerank,
                    ..Default::default()
                };
                let info = db.build_index_with(cfg).map_err(fmt)?;
                db.flush_noting()?;
                println!(
                    "built ANN index on {path}: {} vectors, {} partitions, {} PQ subspaces",
                    info.vectors, info.partitions, info.subspaces
                );
            }
        }
        Command::Search {
            path,
            query,
            query_file,
            top_k,
            visibility,
            passphrase: pp,
        } => {
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            // Search is a pure catalog scan — no access-tracking, no
            // catalog writes. Safe on a read-only handle.
            let pp = secret_for(&path, &pp, &None)?;
            let q = resolve_query(query, query_file)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let hits = db
                .search_in(&q, top_k, mnemo_engine::Metric::Cosine, vis)
                .map_err(fmt)?;
            if hits.is_empty() {
                println!("no results");
            }
            for (m, sim) in hits {
                println!("{sim:.4}  [{}]  {}", m.memory_type.as_str(), m.content);
            }
        }
        Command::Boot {
            path,
            budget,
            thread,
            format,
            who,
            key_file,
            attach,
            passphrase: pp,
        } => {
            // Strictly validate non-empty `--as`/`--role` and `MNEMO_AGENT`/`MNEMO_ROLE`
            // with `valid_agent_id` (CLI error on invalid values), without writing anything.
            let (agent, role) = who.resolve_for_write()?;
            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let specs = attach.resolve_specs(primary_opt)?;
            if path.is_empty() {
                let attached = inspect_attached_brains(&specs, None, None, &pp, &key_file);
                match format {
                    BootFormat::Text => {
                        let max_b = budget.unwrap_or(6000).min(16_384);
                        println!(
                            "primary: unbound (read-only attached brains){}",
                            render_attached_boot_section(&attached, max_b.saturating_sub(48))
                        );
                    }
                    BootFormat::Json => {
                        let doc = serde_json::json!({
                            "primary_unbound": true,
                            "attached": attached,
                        });
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                        );
                    }
                }
                return Ok(());
            }
            let secret = secret_for(&path, &pp, &key_file)?;
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let primary_dims = Some(db.dimensions());
            let primary_emb = db.embedder_identity().ok().flatten();
            let packet = mnemo_engine::boot::build(
                &mut db,
                &mnemo_engine::boot::BootOptions {
                    agent,
                    role,
                    budget,
                    thread,
                },
            )
            .map_err(fmt)?;
            drop(db);
            let attached = if specs.is_empty() {
                Vec::new()
            } else {
                inspect_attached_brains(&specs, primary_dims, primary_emb.as_ref(), &pp, &key_file)
            };
            match format {
                BootFormat::Text => {
                    let max_b = budget.unwrap_or(6000).min(16_384);
                    let remaining = max_b.saturating_sub(packet.text.len());
                    let suffix = render_attached_boot_section(&attached, remaining);
                    if packet.text.ends_with('\n') {
                        print!("{}{}", packet.text, suffix.trim_start_matches('\n'));
                    } else {
                        println!("{}{}", packet.text, suffix);
                    }
                }
                BootFormat::Json => {
                    let mut v =
                        serde_json::to_value(&packet).unwrap_or_else(|_| serde_json::json!({}));
                    if !attached.is_empty() {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert(
                                "attached".into(),
                                serde_json::to_value(&attached)
                                    .unwrap_or_else(|_| serde_json::json!([])),
                            );
                        }
                    }
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
                    );
                }
            }
        }
        Command::About {
            path,
            format,
            manifest_only,
            visibility,
            key_file,
            attach,
            passphrase: pp,
        } => {
            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let specs = attach.resolve_specs(primary_opt)?;
            if path.is_empty() {
                let attached = inspect_attached_brains(&specs, None, None, &pp, &key_file);
                match format {
                    OutputFormat::Json | OutputFormat::Jsonl => {
                        let doc = serde_json::json!({
                            "primary_unbound": true,
                            "attached": attached,
                        });
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                        );
                    }
                    OutputFormat::Table => {
                        println!("# primary: unbound (read-only attached brains)");
                        print_attached_about_table(&attached);
                    }
                }
                return Ok(());
            }
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let secret = secret_for(&path, &pp, &key_file)?;
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let primary_dims = Some(db.dimensions());
            let primary_emb = db.embedder_identity().ok().flatten();
            let attached = if specs.is_empty() {
                Vec::new()
            } else {
                inspect_attached_brains(&specs, primary_dims, primary_emb.as_ref(), &pp, &key_file)
            };
            let stats = db.stats().map_err(fmt)?;
            let snapshots = db.snapshots().len();
            let counts = db.kind_counts().map_err(fmt)?;
            // v0.21.0 (13.7): the records a merge flagged.
            let conflicts = db.merge_conflicts().map_err(fmt)?.len();
            // v0.22.0: read-only sync summary (never exposes group_key).
            let sync_status = db.sync_status(None, false).map_err(fmt)?;
            let now = db.coordination_now();
            let mut entries = db.about_in(vis).map_err(fmt)?;
            // 12.7d: the project essence follows the manifest and the
            // onboarding memories (skipped with --manifest-only).
            let essence = if manifest_only {
                None
            } else {
                db.about_essence().map_err(fmt)?
            };
            let print_essence = || {
                if let Some(render) = &essence {
                    println!();
                    println!("## Project essence");
                    println!();
                    print!("{render}");
                }
            };
            if manifest_only {
                entries.retain(|m| {
                    m.metadata
                        .get("topic")
                        .and_then(|v| v.as_str())
                        .map(|s| s.eq_ignore_ascii_case("manifest"))
                        .unwrap_or(false)
                });
            }
            match format {
                OutputFormat::Json | OutputFormat::Jsonl => {
                    let manifest = entries.iter().find(|m| {
                        m.metadata
                            .get("topic")
                            .and_then(|v| v.as_str())
                            .map(|s| s.eq_ignore_ascii_case("manifest"))
                            .unwrap_or(false)
                    });
                    let sync_json = match &sync_status {
                        Some(st) => serde_json::json!({
                            "enabled": true,
                            "group_id": st.group_id.get(..8).unwrap_or(&st.group_id),
                            "replica_id": st.replica_id.get(..8).unwrap_or(&st.replica_id),
                            "device_label": st.device_label,
                            "peers": st.version_vector.len(),
                            "pending_changes": st.pending_changes,
                            "conflicts": st.conflict_count,
                        }),
                        None => serde_json::json!({ "enabled": false }),
                    };
                    let mut doc = serde_json::json!({
                        "path": path,
                        "stats": {
                            "format_version": stats.format_version,
                            "upgrade_hint": upgrade_hint(&path, stats.format_version),
                            // v0.21.0: tombstones aren't the brain's content.
                            "memories": stats.memories.saturating_sub(counts.tombstones),
                            "counts": {
                                "facts": counts.facts,
                                "turns": counts.turns,
                                "essence": counts.essence,
                                "coordination": counts.coordination,
                            },
                            "dimensions": stats.dimensions,
                            "file_bytes": stats.file_bytes,
                            "encrypted": stats.encrypted,
                            "snapshots": snapshots,
                            "has_index": stats.index.is_some(),
                            "merge_conflicts": conflicts,
                        },
                        "sync": sync_json,
                        "manifest": manifest.map(|m| memory_to_json(m, false)),
                        "onboarding": entries
                            .iter()
                            .map(|m| memory_to_json(m, false))
                            .collect::<Vec<_>>(),
                        "essence": essence.as_deref(),
                    });
                    if !attached.is_empty() {
                        if let Some(obj) = doc.as_object_mut() {
                            obj.insert(
                                "attached".into(),
                                serde_json::to_value(&attached)
                                    .unwrap_or_else(|_| serde_json::json!([])),
                            );
                        }
                    }
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Table => {
                    if term::stdout_is_tty() {
                        let pen = term::Pen::for_stdout(true, None);
                        let live_mems = stats.memories.saturating_sub(counts.tombstones);
                        let counts_line = format!(
                            "{} mem {} {} conf",
                            term::fmt_commas(live_mems),
                            pen.dot(),
                            term::fmt_commas(conflicts)
                        );
                        for line in pen.compact_header(
                            Some("about"),
                            &term::brain_label(&path),
                            &counts_line,
                            None,
                        ) {
                            println!("{line}");
                        }
                        println!("{}", pen.hairline());
                    }
                    // One-line stats header — what kind of file you're looking at.
                    // v0210-6b: a count of one takes the singular.
                    let n = |c: usize, one: &str, many: &str| {
                        format!("{c} {}", if c == 1 { one } else { many })
                    };
                    println!(
                        "# {}  ({}: {}, {}, {} essence, {} coordination · {}-dim · {} · {}{})",
                        path,
                        n(
                            stats.memories.saturating_sub(counts.tombstones),
                            "memory",
                            "memories"
                        ),
                        n(counts.facts, "fact", "facts"),
                        n(counts.turns, "turn", "turns"),
                        counts.essence,
                        counts.coordination,
                        stats.dimensions,
                        if stats.encrypted {
                            "encrypted"
                        } else {
                            "plaintext"
                        },
                        n(snapshots, "snapshot", "snapshots"),
                        if stats.index.is_some() {
                            " · ANN index built"
                        } else {
                            ""
                        },
                    );
                    if let Some(line) = mistagged_line(&mut db) {
                        println!("# {line}");
                    }
                    if conflicts > 0 {
                        println!(
                            "# {conflicts} record{} flagged by a merge as in conflict; \
                             `mnemo inspect` lists them",
                            if conflicts == 1 { "" } else { "s" }
                        );
                    }
                    if let Some(st) = &sync_status {
                        let label = st
                            .device_label
                            .as_deref()
                            .map(|l| format!(" ({l})"))
                            .unwrap_or_default();
                        println!(
                            "# Sync: enabled · group {} · replica {}{} · {} · {} conflict{}",
                            st.group_id.get(..8).unwrap_or(&st.group_id),
                            st.replica_id.get(..8).unwrap_or(&st.replica_id),
                            label,
                            n(st.version_vector.len(), "peer", "peers"),
                            st.conflict_count,
                            if st.conflict_count == 1 { "" } else { "s" },
                        );
                        if let Some(notice) = &st.origin_notice {
                            println!("# WARNING: {notice}");
                        }
                    }
                    if let Some(hint) = upgrade_hint(&path, stats.format_version) {
                        println!("# {hint}");
                    }
                    if entries.is_empty() {
                        println!();
                        println!(
                            "(no onboarding memories — this database has no self-description.)"
                        );
                        println!("To make a database self-describing, store a memory with");
                        println!(
                            "  metadata = {{\"area\": \"onboarding\", \"topic\": \"manifest\"}}"
                        );
                        println!("that introduces the project, embedder, and conventions.");
                        print_essence();
                        print_attached_about_table(&attached);
                    } else {
                        println!();
                        println!(
                            "## Onboarding briefing ({} entries, most important first)",
                            entries.len()
                        );
                        for m in &entries {
                            let topic = m
                                .metadata
                                .get("topic")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let is_scaffold = m
                                .metadata
                                .get("scaffold")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let head = if topic.eq_ignore_ascii_case("manifest") {
                                if is_scaffold {
                                    format!(
                                        "MANIFEST (scaffold — please replace)  (importance={:.2})",
                                        m.importance
                                    )
                                } else {
                                    format!("MANIFEST  (importance={:.2})", m.importance)
                                }
                            } else if topic.is_empty() {
                                format!("(importance={:.2})", m.importance)
                            } else {
                                format!("[{}]  (importance={:.2})", topic, m.importance)
                            };
                            // 13a (13.6): past its review date.
                            let head = match mnemo_engine::stale_since(m, now) {
                                Some(t) => {
                                    format!("{head}  [stale since {}]", mnemo_engine::date_of(t))
                                }
                                None => head,
                            };
                            println!();
                            println!("### {head}");
                            println!("{}", m.content);
                        }
                        print_essence();
                        print_attached_about_table(&attached);
                        println!();
                        println!("## Quick start");
                        println!(
                            "  mnemo list   {path}                 # browse all live memories"
                        );
                        println!("  mnemo recall {path} --query VEC     # multi-signal recall");
                        println!("  mnemo get    {path} <ulid> --verbose # fetch one memory");
                    }
                }
            }
        }
        Command::Get {
            path,
            id,
            key,
            agent,
            shared,
            format,
            verbose,
            vector,
            passphrase: pp,
        } => {
            // `get` is a plain catalog lookup + record read — no writes.
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let m = match key {
                // v0.20.2 (G1): the slot as `history --key` resolves it.
                Some(key) => {
                    use mnemo_engine::KeyScope;
                    let scope = if shared {
                        KeyScope::Shared
                    } else {
                        match agent.or(db.default_agent().map_err(fmt)?) {
                            Some(a) => KeyScope::Private(a),
                            None => KeyScope::private_default(),
                        }
                    };
                    let live = db.history_in(&key, scope).map_err(fmt)?.into_iter().next();
                    live.ok_or_else(|| {
                        format!(
                            "key={key} has no live version in that slot \
                             (`mnemo history --key {key}` shows its chain)"
                        )
                    })?
                }
                None => {
                    let ulid = parse_ulid(id.as_deref().unwrap_or_default())?;
                    db.get(&ulid).map_err(fmt)?
                }
            };
            // One memory: its whole content, even in the table.
            print_memory(&m, format, verbose, vector, true);
        }
        Command::List {
            path,
            format,
            r#type,
            agent,
            limit,
            offset,
            sort,
            vector,
            visibility,
            key_file,
            passphrase: pp,
        } => {
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let secret = secret_for(&path, &pp, &key_file)?;
            let types = match r#type {
                Some(s) => Some(parse_memory_types(&s)?),
                None => None,
            };
            let sort = sort.trim().to_ascii_lowercase();
            if !matches!(sort.as_str(), "created" | "importance" | "id") {
                return Err(format!(
                    "unknown sort '{sort}' (use created, importance, or id)"
                ));
            }
            // `list` is a bulk read of the catalog + record bodies — no writes.
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let mut all = db.memories().map_err(fmt)?;

            // Filter. 13a (RB-013.2): private records only when asked.
            all.retain(|m| vis.shows(m));
            if let Some(ts) = &types {
                all.retain(|m| ts.contains(&m.memory_type));
            }
            if let Some(a) = &agent {
                all.retain(|m| &m.agent_id == a);
            }
            let total_after_filter = all.len();

            // Friendly nudge for unbounded browses on large stores.
            if limit.is_none() && total_after_filter > 10_000 {
                eprintln!(
                    "warning: {} memories — consider --limit; printing all anyway",
                    total_after_filter
                );
            }

            // Sort.
            match sort.as_str() {
                "created" => all.sort_by_key(|m| m.created_at),
                "importance" => {
                    all.sort_by(|a, b| b.importance.total_cmp(&a.importance));
                }
                "id" => all.sort_by_key(|m| m.id),
                _ => unreachable!(),
            }

            // Paginate.
            let start = offset.min(all.len());
            let end = match limit {
                Some(n) => (start + n).min(all.len()),
                None => all.len(),
            };
            let mut page: Vec<Memory> = all[start..end].to_vec();
            // Asked for private records: mark them in the table, as
            // `inspect` badges them.
            if vis.private && matches!(format, OutputFormat::Table) {
                for m in page.iter_mut() {
                    if mnemo_engine::visibility_of(m) == "private" {
                        m.content = format!("[private] {}", m.content);
                    }
                }
            }
            print_memories(&page, total_after_filter, format, vector);
        }
        Command::Export {
            path,
            format,
            r#type,
            agent,
            git,
            visibility,
            output,
            key_file,
            passphrase: pp,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            let types = match r#type {
                Some(s) => Some(parse_memory_types(&s)?),
                None => None,
            };
            if let Some(o) = &output {
                if let (Ok(a), Ok(b)) = (std::fs::canonicalize(o), std::fs::canonicalize(&path)) {
                    if a == b {
                        return Err(format!("refusing to write the export over {path} itself"));
                    }
                }
            }
            let mut db = open_ro(&path, &secret).map_err(fmt)?;
            let summary = db.stats_summary();
            let facts = export::FileFacts {
                format_version: summary.format_version,
                dimensions: summary.dimensions,
            };
            let mut all = db.memories().map_err(fmt)?;
            drop(db);
            // v0.18.1: before the private records leave the list.
            let held = if git {
                export::held_findings(&all)
            } else {
                Default::default()
            };
            // 13a (13.5): private records only when asked, never with --git.
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let vis = if git {
                mnemo_engine::VisibilitySet {
                    private: false,
                    ..vis
                }
            } else {
                vis
            };
            let before = all.len();
            let private = all
                .iter()
                .filter(|m| mnemo_engine::visibility_of(m) == "private")
                .count();
            all.retain(|m| vis.shows(m));
            if vis.private && private > 0 {
                eprintln!(
                    "mnemo: the export includes {private} private record{}",
                    if private == 1 { "" } else { "s" }
                );
            } else if private > 0 && before != all.len() {
                eprintln!(
                    "mnemo: {private} private record{} left out{}",
                    if private == 1 { " was" } else { "s were" },
                    if git {
                        " (`--git` never writes them)"
                    } else {
                        " (`--visibility all` includes them)"
                    }
                );
            }
            let opts = export::ExportOptions {
                format,
                git,
                types,
                agent,
                held,
            };
            let selected = export::select(all, &opts);
            let body = export::render(&selected, &opts, &facts);
            if git {
                eprintln!(
                    "note: the export is plaintext, written by mnemo {} with `--git` to be \
                     committed; read the diff first",
                    env!("CARGO_PKG_VERSION")
                );
            } else {
                eprintln!(
                    "warning: the export is plaintext, not encrypted; keep it as safe as \
                     the file's passphrase"
                );
            }
            match output {
                Some(p) => {
                    export::write_private(&p, &body)?;
                    eprintln!("exported {} memories to {p}", selected.len());
                }
                None => {
                    use std::io::Write;
                    // A closed pipe (`| head`) isn't an error worth a panic.
                    let _ = std::io::stdout().lock().write_all(body.as_bytes());
                }
            }
        }
        Command::Inspect {
            path,
            port,
            open,
            read_only,
            idle_timeout,
            key_file,
            passphrase: pp,
        } => {
            let idle = inspect::parse_idle(&idle_timeout)?;
            let secret = secret_for(&path, &pp, &key_file)?;
            let confirm_enabled = inspect::can_enable_confirm(&path, read_only);
            let loaded = inspect::load(&path, &secret)?;
            let listener = inspect::bind(port).map_err(|e| format!("binding 127.0.0.1: {e}"))?;
            let port = listener
                .local_addr()
                .map_err(|e| format!("binding 127.0.0.1: {e}"))?
                .port();
            let token = inspect::new_token();
            // The link carries a one-time code; the page exchanges it for
            // the token on its first load.
            let code = inspect::new_token();
            let url = format!("http://127.0.0.1:{port}/?c={code}");
            if confirm_enabled {
                println!(
                    "inspecting {path} (1-click decision confirmation enabled; pass --read-only to disable)"
                );
            } else {
                println!("inspecting {path} (read-only; 1-click confirmation disabled)");
            }
            println!("{url}");
            println!("the link opens one tab (it works once); press Ctrl-C to stop");
            {
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
            let watch = inspect::Watch::new();
            if open {
                if let Err(e) = inspect::open_browser(&url, watch.clone()) {
                    eprintln!("warning: couldn't open a browser ({e}); open the URL above");
                } else if cfg!(target_os = "linux") {
                    // RB-004.5 item 5: a snap or flatpak browser can't read
                    // the forwarding page under /tmp (tested: snap Firefox).
                    eprintln!(
                        "note: if the browser says the file can't be found (a snap or \
                         flatpak browser can't read /tmp), copy the link above instead"
                    );
                }
            }
            let state = std::sync::Arc::new(std::sync::Mutex::new(inspect::State::new(
                path,
                secret,
                loaded,
                confirm_enabled,
            )));
            inspect::serve(listener, token, code, state, watch, idle)
                .map_err(|e| format!("serving: {e}"))?;
        }
        Command::Recall {
            path,
            query,
            query_file,
            text,
            keywords,
            no_keywords,
            top_k,
            visibility,
            format,
            r#type,
            agent,
            metric,
            n_probe,
            n_rerank,
            no_track,
            session,
            thread,
            filter,
            max_bytes,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            key_file,
            confirmed,
            attach,
            brain,
            passphrase: pp,
        } => {
            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let specs = attach.resolve_specs(primary_opt)?;
            if !specs.is_empty() {
                run_federated_recall(
                    path,
                    specs,
                    brain,
                    query,
                    query_file,
                    text,
                    keywords,
                    no_keywords,
                    top_k,
                    visibility,
                    format,
                    r#type,
                    agent,
                    metric,
                    n_probe,
                    n_rerank,
                    session,
                    thread,
                    filter,
                    max_bytes,
                    embed_cmd,
                    embed_name,
                    embed_normalize,
                    embed_query,
                    embed_timeout,
                    confirmed,
                    key_file,
                    pp,
                )?;
                return Ok(());
            }
            if let Some(alias) = &brain {
                if alias != "primary" {
                    return Err(format!(
                        "attached brain '{alias}' is not attached (pass --attach {alias}:<path> \
                         or set MNEMO_ATTACH)"
                    ));
                }
            }
            let secret = secret_for(&path, &pp, &key_file)?;
            if query.is_none() && query_file.is_none() && text.is_none() && keywords.is_none() {
                return Err(
                    "recall requires one of --query / --query-file / --text / --keywords".into(),
                );
            }

            // Open the `.mnemo` file for recall:
            //
            // * `--no-track` → `open_read_only` (shared flock,
            //   `track_access=false` on the request). Compatible with
            //   other readers, blocked only by exclusive writers.
            //
            // * default (tracking) → try `open` (exclusive flock) so
            //   recall can bump `accessed_at` / `access_count` in the
            //   catalog. If that fails because another holder has the
            //   shared or exclusive lock, print one line to stderr
            //   and fall back to `open_read_only` + `track_access=false`.
            //
            // Returns `(db, effective_no_track)` so the caller can
            // decide whether to flush after `recall`.
            let open_recall =
                |path: &str,
                 secret: &inspect::Secret,
                 no_track: bool|
                 -> std::result::Result<(Mnemo, bool), mnemo_engine::MnemoError> {
                    if no_track {
                        return open_ro(path, secret).map(|db| (db, true));
                    }
                    match open_rw(path, secret, "recall") {
                        Ok(db) => Ok((db, false)),
                        Err(mnemo_engine::MnemoError::Locked { .. }) => {
                            // R-004.4: open read-only first and print the
                            // notice only if that worked. An exclusive
                            // holder blocks the read-only open too, and
                            // then the `Locked` error is the whole story.
                            // One try (12.4): the write open already
                            // waited `--wait`, and a holder that kept it
                            // out almost always keeps a read out too, so a
                            // second full wait would double the delay.
                            let db = match secret {
                                inspect::Secret::Passphrase(p) => Mnemo::open_read_only(path, p),
                                inspect::Secret::Key(k) => Mnemo::open_read_only_with_key(path, k),
                            }?;
                            eprintln!(
                                "mnemo: another process holds the lock on {path}; \
                                 running recall read-only with --no-track"
                            );
                            Ok((db, true))
                        }
                        // The v8 sunset: a v8 file recalls read-only.
                        Err(mnemo_engine::MnemoError::FormatTooOld { version: 8 }) => {
                            let db = open_ro(path, secret)?;
                            eprintln!(
                                "mnemo: {path} is a v8 file, which opens read-only; running \
                                 recall with --no-track (`mnemo compact` converts it to v9)"
                            );
                            Ok((db, true))
                        }
                        Err(e) => Err(e),
                    }
                };

            // Resolve the query vector. The `--text` branch opens the
            // database up front so it can register an embedder on the
            // handle (`set_embedder`) and run it; it uses the same
            // lock-fallback as the vector branch. The vector branches
            // defer the open until after we've built `req`.
            // FMT-9d: `--keywords` adds a BM25 term; `--text` without an
            // embedder is keyword-only on v9.
            // 12.3 step 4: `--no-keywords` is `--keywords ""`, vector only.
            let mut keyword: Option<String> = if no_keywords {
                Some(String::new())
            } else {
                keywords
            };
            // The query text, for keyword matching (hybrid by default).
            let mut query_text: Option<String> = None;
            let (q, mut db_opt, mut effective_no_track) = match text {
                Some(text) => {
                    // 12.3 step 5: `--embed-cmd`, or else the built-in
                    // embedder, loaded (or fetched) before the open so no lock
                    // is held meanwhile. The built-in is used only on a file
                    // that records its identity, so a recall never records
                    // one; otherwise (and offline, or in a build without it)
                    // `--text` is matched by keyword only on a v9 file.
                    let mut builtin =
                        (embed_cmd.is_none() && builtin_ready()).then(builtin_embedder);
                    let (mut db, mut effective_no_track) =
                        open_recall(&path, &secret, no_track).map_err(fmt)?;
                    if embed_cmd.is_none() && builtin.is_none() {
                        let recorded = db.embedder_identity().map_err(fmt)?;
                        if recorded.is_some() && recorded == builtin_identity() {
                            // The first use on a file the built-in wrote: fetch
                            // the model with the file closed, then open again.
                            drop(db);
                            builtin = Some(builtin_embedder());
                            (db, effective_no_track) =
                                open_recall(&path, &secret, no_track).map_err(fmt)?;
                        }
                    }
                    let embedder = if embed_cmd.is_some() {
                        Ok(new_embedder(
                            embed_cmd.as_deref(),
                            embed_name.as_deref(),
                            embed_normalize,
                            embed_timeout,
                            embed_query.as_deref().unwrap_or_default(),
                            Some(db.dimensions()),
                        )?)
                    } else {
                        let recorded = db.embedder_identity().map_err(fmt)?;
                        match builtin {
                            Some(Ok(b)) if recorded.as_ref() == Some(&b.identity()) => Ok(b),
                            Some(Err(e)) => Err(e),
                            _ => Err(match recorded {
                                Some(r) => format!(
                                    "this file's embedder is {:?}, not the built-in (pass \
                                     --embed-cmd and --embed-name for it)",
                                    r.name
                                ),
                                None if builtin_identity().is_none() => {
                                    "this build has no built-in embedder".to_string()
                                }
                                None => "this file records no embedder yet".to_string(),
                            }),
                        }
                    };
                    match embedder {
                        Ok(embedder) => {
                            db.set_embedder(embedder).map_err(fmt)?;
                            let vector = {
                                let embedder_ref = db.embedder().ok_or_else(|| {
                                    "embedder vanished after set_embedder".to_string()
                                })?;
                                // 12.3 step 4: the query side.
                                let mut vs =
                                    embedder_ref.embed_query(&[text.as_str()]).map_err(fmt)?;
                                vs.pop()
                                    .ok_or_else(|| "embedder returned no vector".to_string())?
                            };
                            query_text = Some(text);
                            (vector, Some(db), effective_no_track)
                        }
                        Err(why) => {
                            if no_keywords {
                                return Err(format!(
                                    "--no-keywords with --text needs an embedder: {why}"
                                ));
                            }
                            // No embedder: keyword-only recall, which needs v9.
                            if db.stats_summary().format_version < 9 {
                                return Err(format!(
                                    "--text needs an embedder on a v8 file (or a v9 file, \
                                     which can recall by keyword): {why}"
                                ));
                            }
                            eprintln!("mnemo: recalling by keywords only: {why}");
                            if keyword.is_none() {
                                keyword = Some(text);
                            }
                            (Vec::new(), Some(db), effective_no_track)
                        }
                    }
                }
                None if query.is_none() && query_file.is_none() => (Vec::new(), None, no_track),
                None => (resolve_query(query, query_file)?, None, no_track),
            };

            let metric = parse_metric(&metric)?;
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let mut req = RecallRequest::new(q)
                .top_k(top_k)
                .metric(metric)
                .visibility(vis)
                .confirmed_only(confirmed);
            if let Some(k) = keyword {
                req = req.keywords(k);
            }
            if let Some(t) = query_text {
                req = req.text(t);
            }
            if let Some(s) = r#type {
                req = req.types(parse_memory_types(&s)?);
            }
            if let Some(a) = agent {
                req = req.agent(a);
            }
            if let Some(n) = n_probe {
                req = req.n_probe(n);
            }
            if let Some(n) = n_rerank {
                req = req.n_rerank(n);
            }
            // Phase 12.6: parse --session and the repeatable --filter
            // expressions into a single `Filter`. Empty filter == no
            // constraints.
            let mut f = mnemo_engine::Filter::default();
            if let Some(s) = session {
                f = f.with_session(s);
            }
            if let Some(t) = thread {
                f = thread_filter(f, t);
            }
            for expr in filter {
                f = parse_filter_expr(&expr, f)?;
            }
            req = req.filter(f);
            if let Some(b) = max_bytes {
                req = req.max_bytes(b);
            }

            // If the vector branch didn't pre-open, open now with the
            // same fallback semantics.
            let mut db = match db_opt.take() {
                Some(db) => db,
                None => {
                    let (db, eff_no_track) = open_recall(&path, &secret, no_track).map_err(fmt)?;
                    effective_no_track = eff_no_track;
                    db
                }
            };
            if effective_no_track {
                req = req.track_access(false);
            }
            let resp = db.recall_budgeted(&req).map_err(fmt)?;
            warn_late_notices(&db);
            // R-001.4: a tracking recall mutates the catalog's
            // `accessed_at` / `access_count` in memory. Flush before
            // exit so the bumps reach disk — otherwise the usage
            // saturation signal is reset to zero on the next CLI
            // invocation. The read-only / fallback path doesn't
            // mutate, so skip the flush and avoid the needless
            // `ReadOnly` error from a read-only handle.
            if !effective_no_track {
                db.flush_noting()?;
            }
            let hint = if confirmed && resp.hits.is_empty() {
                let unconfirmed = db.count_unconfirmed_live_facts(vis).map_err(fmt)?;
                mnemo_engine::confirmed_empty_hint(unconfirmed)
            } else {
                None
            };
            print_recall_hits(&resp.hits, format, hint.as_deref());
            // Phase 12.8: if the max_bytes budget cut anything, say
            // so on stderr so pipelines / scripts know the result is
            // bounded. The stdout format stays unchanged so existing
            // parsers keep working.
            if resp.truncated {
                eprintln!(
                    "(truncated: hits dropped by --max-bytes; rerun with a larger \
                     budget or smaller --top-k to see more)"
                );
            }
        }
        Command::Stale {
            path,
            mine,
            visibility,
            format,
            who,
            passphrase: pp,
        } => {
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let (agent, _) = who.resolve()?;
            if mine && agent.is_none() {
                return Err("--mine needs --as or MNEMO_AGENT".into());
            }
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_ro(&path, &pp).map_err(fmt)?;
            note_mistagged(&mut db);
            let mut rows = db.stale().map_err(fmt)?;
            // v0.20.2 (G8): and the old unkeyed episodic facts, oldest first.
            rows.extend(db.stale_unkeyed().map_err(fmt)?);
            // v0.24.0 (`REV-027.3`, `REV-018.2`): expired memories and drifted
            // local repo file refs.
            rows.extend(db.stale_expired().map_err(fmt)?);
            if let Ok(cwd) = std::env::current_dir() {
                rows.extend(db.stale_refs(&cwd).map_err(fmt)?);
            }
            rows.sort_by_key(|r| (r.since, r.id));
            if mine {
                rows.retain(|r| r.whose == agent);
            }
            // RB-013.2: private records only when asked.
            rows.retain(|r| vis.shows_level(&r.visibility));
            let json = |r: &mnemo_engine::Stale| {
                serde_json::json!({
                    "id": r.id.to_string(), "what": r.what, "since": r.since,
                    "text": r.text, "whose": r.whose,
                })
            };
            match format {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::Value::Array(rows.iter().map(json).collect())
                ),
                OutputFormat::Jsonl => rows.iter().for_each(|r| println!("{}", json(r))),
                OutputFormat::Table => {
                    if rows.is_empty() {
                        println!("nothing stale");
                    }
                    for r in &rows {
                        println!(
                            "{}  {}  stale since {}{}  {}",
                            r.id,
                            r.what,
                            mnemo_engine::date_of(r.since),
                            r.whose
                                .as_deref()
                                .map(|w| format!(" ({w})"))
                                .unwrap_or_default(),
                            r.text
                        );
                    }
                }
            }
        }
        Command::Dedupe {
            path,
            threshold,
            jaccard,
            apply,
            format,
            visibility,
            passphrase: pp,
        } => {
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            let pp = secret_for(&path, &pp, &None)?;
            let opts = mnemo_engine::DedupeOptions {
                cosine_threshold: threshold,
                jaccard_threshold: jaccard,
                visibility: vis,
                ..Default::default()
            };
            let (pairs, applied) = if apply {
                let mut db = open_w(&path, &pp, "dedupe").map_err(fmt)?;
                let pairs = db.find_duplicates(&opts).map_err(fmt)?;
                let report = if pairs.is_empty() {
                    mnemo_engine::DedupeApplyReport::default()
                } else {
                    let r = db.apply_dedupe(&pairs).map_err(fmt)?;
                    db.flush_noting()?;
                    r
                };
                (pairs, Some(report))
            } else {
                // Strictly read-only dry-run: zero bytes modified.
                let mut db = open_r(&path, &pp).map_err(fmt)?;
                let pairs = db.find_duplicates(&opts).map_err(fmt)?;
                (pairs, None)
            };
            match format {
                OutputFormat::Json => {
                    let doc = serde_json::json!({
                        "dry_run": !apply,
                        "cosine_threshold": threshold,
                        "jaccard_threshold": jaccard,
                        "count": pairs.len(),
                        "pairs": pairs,
                        "applied": applied,
                    });
                    println!("{doc}");
                }
                OutputFormat::Jsonl => {
                    for p in &pairs {
                        println!("{}", serde_json::to_string(p).unwrap_or_default());
                    }
                }
                OutputFormat::Table => {
                    let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
                    if pairs.is_empty() {
                        println!(
                            "{} no near-duplicate facts found (cosine >= {threshold:.2}, jaccard >= {jaccard:.2})",
                            pen.glyph_str(term::Glyph::Ok)
                        );
                    } else {
                        let mode = if apply {
                            pen.paint(term::Tone::Teal, "applied")
                        } else {
                            pen.paint(term::Tone::Amber, "dry-run")
                        };
                        println!(
                            "{} {} near-duplicate pair(s) [{}] (cosine >= {threshold:.2}, jaccard >= {jaccard:.2})",
                            pen.glyph_str(if apply {
                                term::Glyph::Ok
                            } else {
                                term::Glyph::Attention
                            }),
                            pairs.len(),
                            mode
                        );
                        for p in &pairs {
                            let key_note = p
                                .keep_key
                                .as_deref()
                                .map(|k| format!(" [key:{k}]"))
                                .unwrap_or_default();
                            println!(
                                "  {} {}  keep {}{}  {}  supersede {}",
                                pen.paint(
                                    term::Tone::Dim,
                                    &format!("cos={:.3} jac={:.2}", p.cosine, p.jaccard)
                                ),
                                pen.paint(term::Tone::Dim, &format!("({})", p.visibility)),
                                pen.paint(term::Tone::Teal, &p.keep_id.to_string()),
                                key_note,
                                pen.dot(),
                                pen.paint(term::Tone::Amber, &p.duplicate_id.to_string()),
                            );
                            println!("      keep: {}", p.keep_preview);
                            println!("      dup:  {}", p.duplicate_preview);
                        }
                        if let Some(r) = applied {
                            println!(
                                "  superseded {} duplicate(s) (non-destructive via _mnemo.superseded_by)",
                                r.superseded
                            );
                        } else {
                            println!(
                                "  {}",
                                pen.paint(
                                    term::Tone::Dim,
                                    "dry-run only — rerun with --apply to supersede older duplicates"
                                )
                            );
                        }
                    }
                }
            }
        }
        Command::Consolidate {
            path,
            candidates: _,
            since,
            budget,
            format,
            passphrase: pp,
        } => {
            let since_ts = since
                .as_deref()
                .map(|s| parse_when(s, false).map_err(|e| format!("--since: {e}")))
                .transpose()?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let opts = mnemo_engine::ConsolidateOptions::default()
                .since(since_ts)
                .budget_bytes(budget)
                .workdir(std::env::current_dir().ok());
            let packet = db.consolidate_candidates(&opts).map_err(fmt)?;
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&packet).unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Jsonl => {
                    println!(
                        "{}",
                        serde_json::to_string(&packet).unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Table => {
                    let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
                    if pen.tier().is_styled() {
                        println!(
                            "{} {} {}",
                            pen.glyph_str(term::Glyph::Active),
                            pen.paint(term::Tone::Teal, "consolidate"),
                            pen.paint(term::Tone::Dim, "(read-only prep)")
                        );
                    }
                    print!("{}", packet.render_markdown(budget));
                }
            }
        }
        Command::Policy {
            cmd,
            key_file,
            passphrase,
        } => {
            let code = policy_cmd::run(cmd, |p| secret_for(p, &passphrase, &key_file))?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Pinned {
            path,
            scope,
            budget,
            unlimited,
            format,
            key_file,
            passphrase,
        } => {
            let sec = secret_for(&path, &passphrase, &key_file)?;
            v0280_cmd::run_pinned(&path, &sec, scope.as_deref(), budget, unlimited, format)?;
        }
        Command::Unpin {
            path,
            id,
            key_file,
            passphrase,
        } => {
            let sec = secret_for(&path, &passphrase, &key_file)?;
            let target = id.ok_or_else(|| "`unpin` requires an ID or key".to_string())?;
            v0280_cmd::run_unpin(&path, &sec, &target)?;
        }
        Command::Link {
            cmd,
            file,
            role,
            scope,
            note,
            brain,
            key_file,
            passphrase,
        } => {
            let sec = secret_for(&brain, &passphrase, &key_file)?;
            v0280_cmd::run_link(&brain, &sec, cmd, file, role, scope, note)?;
        }
        Command::Render {
            path,
            wiki,
            prefix,
            pinned,
            scope,
            columns,
            format,
            out,
            key_file,
            passphrase,
        } => {
            let sec = secret_for(&path, &passphrase, &key_file)?;
            v0280_cmd::run_render(
                &path, &sec, wiki, prefix, pinned, scope, columns, format, out,
            )?;
        }
        Command::Doctor {
            path,
            verify,
            format,
            attach,
            passphrase: pp,
        } => {
            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let specs = attach.resolve_specs(primary_opt)?;
            let (mut report, attached) = if path.is_empty() {
                let attached = inspect_attached_brains(&specs, None, None, &pp, &None);
                let mut r = mnemo_engine::DoctorReport::unbound();
                if !attached.is_empty() {
                    r.push_check(attached_doctor_check(&attached));
                }
                (r, attached)
            } else {
                let pp_secret = secret_for(&path, &pp, &None)?;
                let mut db = open_r(&path, &pp_secret).map_err(fmt)?;
                let primary_dims = Some(db.dimensions());
                let primary_emb = db.embedder_identity().ok().flatten();
                let opts = mnemo_engine::DoctorOptions::default()
                    .verify(verify)
                    .workdir(std::env::current_dir().ok());
                let mut report = db.doctor(&opts).map_err(fmt)?;
                drop(db);
                let attached = if specs.is_empty() {
                    Vec::new()
                } else {
                    inspect_attached_brains(&specs, primary_dims, primary_emb.as_ref(), &pp, &None)
                };
                if !attached.is_empty() {
                    report.push_check(attached_doctor_check(&attached));
                }
                (report, attached)
            };
            if let Some(ws_check) = workspaces_cmd::workspaces_doctor_check() {
                report.push_check(ws_check);
            }
            match format {
                OutputFormat::Json => {
                    let mut v =
                        serde_json::to_value(&report).unwrap_or_else(|_| serde_json::json!({}));
                    if !attached.is_empty() {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert(
                                "attached".into(),
                                serde_json::to_value(&attached)
                                    .unwrap_or_else(|_| serde_json::json!([])),
                            );
                        }
                    }
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Jsonl => {
                    for c in &report.checks {
                        println!("{}", serde_json::to_string(c).unwrap_or_default());
                    }
                }
                OutputFormat::Table => {
                    let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
                    let (top_glyph, top_tone) = match report.status {
                        mnemo_engine::DoctorStatus::Ok => (term::Glyph::Ok, term::Tone::Teal),
                        mnemo_engine::DoctorStatus::Warn => {
                            (term::Glyph::Attention, term::Tone::Amber)
                        }
                        mnemo_engine::DoctorStatus::Issue => {
                            (term::Glyph::Error, term::Tone::Crimson)
                        }
                    };
                    println!(
                        "{} {}  {}  {}",
                        pen.glyph_str(top_glyph),
                        pen.paint(top_tone, &format!("doctor: {}", report.status.as_str())),
                        pen.paint(
                            term::Tone::Dim,
                            &format!(
                                "v{} {} {} live {} {} snapshots",
                                report.format_version,
                                pen.dot(),
                                term::fmt_commas(report.live_memories),
                                pen.dot(),
                                report.snapshots
                            )
                        ),
                        if path.is_empty() {
                            "unbound (attached)".to_string()
                        } else {
                            term::brain_label(&path)
                        }
                    );
                    for c in &report.checks {
                        let (g, t) = match c.status {
                            mnemo_engine::DoctorStatus::Ok => (term::Glyph::Ok, term::Tone::Teal),
                            mnemo_engine::DoctorStatus::Warn => {
                                (term::Glyph::Attention, term::Tone::Amber)
                            }
                            mnemo_engine::DoctorStatus::Issue => {
                                (term::Glyph::Error, term::Tone::Crimson)
                            }
                        };
                        let act = c
                            .action
                            .as_deref()
                            .map(|a| format!("  {} {}", pen.dot(), pen.paint(term::Tone::Dim, a)))
                            .unwrap_or_default();
                        println!(
                            "  {} {:<16} [{}]  {}{}",
                            pen.glyph_str(g),
                            pen.paint(t, &c.id),
                            c.status.as_str(),
                            c.summary,
                            act
                        );
                    }
                }
            }
        }
        Command::Supersede {
            path,
            id,
            by,
            who,
            passphrase: pp,
        } => {
            let (agent, role) = who.resolve()?;
            let old = parse_ulid(id.as_deref().unwrap_or_default())?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "supersede").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let by = match parse_ulid(&by) {
                Ok(u) => u,
                Err(_) => {
                    use mnemo_engine::KeyScope;
                    let scope = match db.default_agent().map_err(fmt)? {
                        Some(a) => KeyScope::Private(a),
                        None => KeyScope::private_default(),
                    };
                    let live = db.history_in(&by, scope).map_err(fmt)?.into_iter().next();
                    live.ok_or_else(|| {
                        format!("--by {by}: not a ULID, and no key of that name has a live version")
                    })?
                    .id
                }
            };
            let outcome = db.supersede(&old, &by).map_err(fmt)?;
            db.flush_noting()?;
            let s = match outcome {
                mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                _ => "superseded",
            };
            println!("{old}\t{s}\tby {by}");
        }
        Command::Forget {
            path,
            id,
            who,
            attach,
            brain,
            passphrase: pp,
        } => {
            let path = resolve_write_target_path(&path, &attach, brain.as_deref())?;
            let (agent, role) = who.resolve()?;
            let id = parse_ulid(id.as_deref().unwrap_or_default())?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "forget").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            // A record already forgotten (or never there) is no forget: say so.
            db.get(&id)
                .map_err(|_| format!("no live memory {id} to forget"))?;
            db.delete(&id).map_err(fmt)?;
            db.flush_noting()?;
            println!("{id}\tforgotten");
        }
        Command::Stats {
            path,
            format,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let v = mnemo_engine::mcp::stats_json(&mut db).map_err(fmt)?;
            match format {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::to_string_pretty(&v).unwrap_or_else(|_| "{}".into())
                ),
                OutputFormat::Jsonl => println!("{v}"),
                OutputFormat::Table => {
                    if let Some(obj) = v.as_object() {
                        let w = obj.keys().map(String::len).max().unwrap_or(0);
                        for (k, val) in obj {
                            let shown = match val {
                                serde_json::Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            println!("{k:<w$}  {shown}");
                        }
                    }
                }
            }
        }
        Command::Wait {
            path,
            timeout,
            json,
            who,
            passphrase: pp,
        } => {
            // RB-017.2: the per-session switch stops a waiter too.
            if std::env::var("MNEMO_WAKE").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
                return Err(
                    "MNEMO_WAKE=off: this session wakes for nothing, so `mnemo wait` \
                            doesn't wait"
                        .into(),
                );
            }
            let (agent, role) = who.resolve()?;
            let agent = agent.ok_or("`mnemo wait` needs an agent: --as or MNEMO_AGENT")?;
            // RB-017.5: the key, once.
            let secret = secret_for(&path, &pp, &None)?;
            let code = wait::run(wait::Opts {
                path: std::path::PathBuf::from(&path),
                agent,
                role,
                timeout,
                json,
                secret,
            });
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Watch {
            path,
            once,
            interval,
            format,
            no_clear,
            width,
            key_file,
            passphrase: pp,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            watch::run(watch::Opts {
                path: std::path::PathBuf::from(&path),
                once,
                interval,
                format,
                no_clear,
                width,
                secret,
            })?;
        }
        Command::Sync {
            cmd,
            brain: path,
            key_file,
            passphrase: pp,
            format,
        } => {
            let secret = secret_for(&path, &pp, &key_file)?;
            sync_cmd::run(
                cmd,
                &path,
                format,
                |p| open_ro(p, &secret).map_err(fmt),
                |p, op| open_rw(p, &secret, op).map_err(fmt),
            )?;
        }
        Command::Wake {
            cmd,
            who,
            brain: path,
            passphrase: pp,
        } => {
            let (agent, _) = who.resolve()?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "wake").map_err(fmt)?;
            if agent.is_some() {
                db.set_author(agent);
            }
            match cmd {
                WakeCmd::Pause | WakeCmd::Resume => {
                    let pause = matches!(cmd, WakeCmd::Pause);
                    let o = db.set_wake_paused(pause).map_err(fmt)?;
                    db.flush_noting()?;
                    let word = if pause { "paused" } else { "resumed" };
                    match o {
                        mnemo_engine::WriteOutcome::Unchanged => {
                            println!("wake-ups were already {word}")
                        }
                        _ => println!("wake-ups {word} for every session of this brain"),
                    }
                }
                WakeCmd::Status => {
                    match db.wake_paused().map_err(fmt)? {
                        Some((by, at)) => {
                            println!("wake-ups: paused (by {by}, {})", export::rfc3339(at))
                        }
                        None => println!("wake-ups: on"),
                    }
                    if std::env::var("MNEMO_WAKE").is_ok_and(|v| v.eq_ignore_ascii_case("off")) {
                        println!("MNEMO_WAKE=off: this session wakes for nothing");
                    }
                    let cwd = std::env::current_dir().unwrap_or_default();
                    let dir = project::workspace_root(&cwd);
                    let found = cross_session_inbound(&dir);
                    if found.is_empty() {
                        println!(
                            "crossSessionInbound: not set in the settings files found (keep it \
                             `accept` for this project's sessions)"
                        );
                    }
                    for (f, v) in found {
                        let note = if v == "accept" {
                            ""
                        } else {
                            " (wake-ups through a session's socket need `accept`)"
                        };
                        println!("crossSessionInbound: {v} in {f}{note}");
                    }
                }
            }
        }
        Command::Task {
            cmd,
            who,
            brain: path,
            passphrase: pp,
        } => {
            let (agent, role) = if matches!(cmd, TaskCmd::Add { .. }) {
                who.resolve_for_write()?
            } else {
                who.resolve()?
            };
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "task").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
            }
            if agent.is_some()
                && matches!(
                    cmd,
                    TaskCmd::Add { .. }
                        | TaskCmd::Next
                        | TaskCmd::Take { .. }
                        | TaskCmd::Update { .. }
                )
            {
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let task_json = |t: &mnemo_engine::Task| {
                serde_json::json!({
                    "slug": t.slug, "title": t.title, "body": t.body, "role": t.role,
                    "status": t.status, "owner": t.owner, "creator": t.creator,
                    "after": t.after, "pre_approved": t.pre_approved, "refs": t.refs,
                    "created_at": t.created_at, "history": t.history,
                })
            };
            let row = |t: &mnemo_engine::Task| {
                format!(
                    "{}  [{}{}]  {}{}",
                    t.slug,
                    t.status,
                    t.owner
                        .as_deref()
                        .map(|o| format!(", {o}"))
                        .unwrap_or_default(),
                    t.title,
                    t.role
                        .as_deref()
                        .map(|r| format!("  (for {r})"))
                        .unwrap_or_default()
                )
            };
            let out: std::result::Result<(), String> = match &cmd {
                TaskCmd::Add {
                    title,
                    body,
                    for_role,
                    after,
                    pre_approved,
                    slug,
                    refs,
                } => {
                    let mut spec = mnemo_engine::TaskSpec::new(title.clone());
                    spec.body = body.clone();
                    spec.role = for_role.clone();
                    spec.after = after.clone();
                    spec.pre_approved = *pre_approved;
                    spec.slug = slug.clone();
                    spec.refs = refs.clone();
                    let (t, o) = db.task_add(&spec).map_err(fmt)?;
                    let o = match o {
                        mnemo_engine::WriteOutcome::Added => "added",
                        mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                        _ => "updated",
                    };
                    println!("{}\t{o}\t{}", t.slug, t.status);
                    Ok(())
                }
                TaskCmd::Next => match db.task_next(role.as_deref()).map_err(fmt)? {
                    Some(t) => {
                        println!(
                            "{}\t{}\t{}\t{}",
                            t.task.slug,
                            t.token,
                            export::rfc3339(t.expires_at),
                            t.task.title
                        );
                        if let Some(o) = &t.reclaimed_from {
                            eprintln!("mnemo: taken back from {o}, whose claim lapsed");
                        }
                        Ok(())
                    }
                    None => Err(format!(
                        "nothing to take for {}",
                        role.as_deref()
                            .map(|r| format!("role {r}"))
                            .unwrap_or("no role".into())
                    )),
                },
                TaskCmd::Take { slug } => {
                    let t = db.task_take(slug, role.as_deref()).map_err(fmt)?;
                    println!(
                        "{}\t{}\t{}\t{}",
                        t.task.slug,
                        t.token,
                        export::rfc3339(t.expires_at),
                        t.task.title
                    );
                    if let Some(o) = &t.reclaimed_from {
                        eprintln!("mnemo: taken back from {o}, whose claim lapsed");
                    }
                    Ok(())
                }
                TaskCmd::Update {
                    slug,
                    after: Some(after),
                    ..
                } => {
                    let (t, o) = db.task_set_after(slug, after).map_err(fmt)?;
                    let o = match o {
                        mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                        _ => "updated",
                    };
                    println!("{}\t{o}\tafter: {}", t.slug, t.after.join(","));
                    Ok(())
                }
                TaskCmd::Update {
                    slug,
                    status,
                    note,
                    token,
                    after: None,
                } => {
                    match db
                        .task_update(slug, status.as_deref(), note.as_deref(), token.as_deref())
                        .map_err(fmt)?
                    {
                        mnemo_engine::TaskOutcome::Updated(t, claim) => {
                            match claim {
                                // RB-012.1: the claim the owner now holds.
                                Some(c) => {
                                    println!(
                                        "{}\t{}\t{}\t{}",
                                        t.slug,
                                        t.status,
                                        c.token,
                                        export::rfc3339(c.expires_at)
                                    );
                                    if c.retaken {
                                        eprintln!(
                                            "mnemo: your claim had lapsed and nobody took {}, so \
                                             it's yours again, with a new token",
                                            t.slug
                                        );
                                    }
                                }
                                None => println!("{}\t{}", t.slug, t.status),
                            }
                            if status
                                .as_deref()
                                .is_some_and(|s| matches!(s, "ready" | "done"))
                            {
                                let task_start_ts = t
                                    .history
                                    .iter()
                                    .rev()
                                    .find(|h| {
                                        h.get("to").and_then(serde_json::Value::as_str)
                                            == Some("active")
                                    })
                                    .and_then(|h| h.get("at").and_then(serde_json::Value::as_i64))
                                    .unwrap_or(t.created_at);
                                if let Ok(act) = db.consolidation_activity(
                                    Some(task_start_ts),
                                    Some(t.id),
                                    Some(&t.slug),
                                ) {
                                    if !act.has_decision_since
                                        && (act.non_marker_turns_since > 0
                                            || git_has_changes_since(task_start_ts))
                                    {
                                        eprintln!(
                                            "mnemo: task '{}' marked {} without a new decision/fact recorded — consider `mnemo remember --key decision.<topic> --ref {} --confirm ...`",
                                            t.slug, t.status, t.slug
                                        );
                                    }
                                }
                            }
                            Ok(())
                        }
                        mnemo_engine::TaskOutcome::Lost(mnemo_engine::TaskLost::TakenBack) => {
                            Err(format!(
                                "lost: another agent took {slug} back after your claim lapsed; \
                                 nothing changed"
                            ))
                        }
                        mnemo_engine::TaskOutcome::Lost(mnemo_engine::TaskLost::OtherToken) => {
                            Err(format!(
                                "lost: that token isn't {slug}'s claim's (another session of \
                                 yours may hold it); nothing changed"
                            ))
                        }
                    }
                }
                TaskCmd::List {
                    status,
                    for_role,
                    format,
                } => {
                    let ts = db
                        .tasks(status.as_deref(), for_role.as_deref())
                        .map_err(fmt)?;
                    match format {
                        OutputFormat::Json => println!(
                            "{}",
                            serde_json::Value::Array(ts.iter().map(task_json).collect())
                        ),
                        OutputFormat::Jsonl => ts.iter().for_each(|t| println!("{}", task_json(t))),
                        OutputFormat::Table => {
                            if ts.is_empty() {
                                println!("no tasks");
                            }
                            ts.iter().for_each(|t| println!("{}", row(t)));
                        }
                    }
                    Ok(())
                }
                TaskCmd::Get { slug, format } => match db.task(slug).map_err(fmt)? {
                    None => Err(format!("no task {slug:?}")),
                    Some(t) => {
                        match format {
                            OutputFormat::Table => {
                                println!("{}", row(&t));
                                for l in t.body.lines() {
                                    println!("    {l}");
                                }
                                if !t.after.is_empty() {
                                    println!("    after: {}", t.after.join(", "));
                                }
                                if !t.refs.is_empty() {
                                    println!("    refs: {}", t.refs.join(", "));
                                }
                                for h in &t.history {
                                    println!(
                                        "    {} {} -> {} by {}{}",
                                        export::rfc3339(h["at"].as_i64().unwrap_or(0)),
                                        h["from"].as_str().unwrap_or(""),
                                        h["to"].as_str().unwrap_or(""),
                                        h["by"].as_str().unwrap_or(""),
                                        h["note"]
                                            .as_str()
                                            .map(|n| format!(": {n}"))
                                            .unwrap_or_default()
                                    );
                                }
                            }
                            _ => println!("{}", task_json(&t)),
                        }
                        Ok(())
                    }
                },
            };
            db.flush_noting()?;
            out?;
        }
        Command::Finding {
            cmd,
            who,
            brain: path,
            passphrase: pp,
        } => {
            let writes = !matches!(cmd, FindingCmd::List { .. } | FindingCmd::Get { .. });
            let (agent, role) = if writes {
                who.resolve_for_write()?
            } else {
                who.resolve()?
            };
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = if writes {
                open_w(&path, &pp, "finding").map_err(fmt)?
            } else {
                open_ro(&path, &pp).map_err(fmt)?
            };
            if agent.is_some() {
                db.set_author(agent.clone());
            }
            if writes && agent.is_some() {
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let row = |f: &mnemo_engine::Finding| {
                format!(
                    "{}  [{}]  {} {}  {}",
                    f.id, f.status, f.category, f.priority, f.title
                )
            };
            let out: std::result::Result<(), String> = match &cmd {
                FindingCmd::Add {
                    id,
                    category,
                    priority,
                    title,
                    body,
                    refs,
                } => {
                    let mut spec = mnemo_engine::FindingSpec::new(
                        id.clone(),
                        category.clone(),
                        priority.clone(),
                        title.clone(),
                    );
                    spec.body = body.clone();
                    spec.refs = refs.clone();
                    let f = db.finding_add(&spec).map_err(fmt)?;
                    println!("{}\t{}", f.id, f.status);
                    Ok(())
                }
                FindingCmd::Triage { id, status, text } => {
                    let f = db.finding_triage(id, status, text).map_err(fmt)?;
                    println!("{}\t{}", f.id, f.status);
                    Ok(())
                }
                FindingCmd::Verify { id, verified_ref } => {
                    let f = db.finding_verify(id, verified_ref).map_err(fmt)?;
                    println!("{}\t{}", f.id, f.status);
                    Ok(())
                }
                FindingCmd::List {
                    status,
                    batch,
                    category,
                    priority,
                    format,
                } => {
                    let mut filter = mnemo_engine::FindingFilter::default();
                    filter.status = status.clone();
                    filter.batch = batch.clone();
                    filter.category = category.clone();
                    filter.priority = priority.clone();
                    let fs = db.findings(&filter).map_err(fmt)?;
                    match format {
                        OutputFormat::Json => println!(
                            "{}",
                            serde_json::Value::Array(fs.iter().map(finding_json).collect())
                        ),
                        OutputFormat::Jsonl => {
                            fs.iter().for_each(|f| println!("{}", finding_json(f)))
                        }
                        OutputFormat::Table => {
                            if fs.is_empty() {
                                println!("no findings");
                            }
                            fs.iter().for_each(|f| println!("{}", row(f)));
                        }
                    }
                    Ok(())
                }
                FindingCmd::Get { id, format } => match db.finding(id).map_err(fmt)? {
                    None => Err(format!("no finding {id:?}")),
                    Some(f) => {
                        match format {
                            OutputFormat::Table => {
                                println!("{}", row(&f));
                                for l in f.body.lines() {
                                    println!("    {l}");
                                }
                                if !f.refs.is_empty() {
                                    println!("    refs: {}", f.refs.join(", "));
                                }
                                for h in &f.history {
                                    println!(
                                        "    {} {} -> {} by {}{}",
                                        export::rfc3339(h["at"].as_i64().unwrap_or(0)),
                                        h["from"].as_str().unwrap_or(""),
                                        h["to"].as_str().unwrap_or(""),
                                        h["by"].as_str().unwrap_or(""),
                                        h["note"]
                                            .as_str()
                                            .map(|n| format!(": {n}"))
                                            .unwrap_or_default()
                                    );
                                }
                            }
                            _ => println!("{}", finding_json(&f)),
                        }
                        Ok(())
                    }
                },
            };
            if writes {
                db.flush_noting()?;
            }
            out?;
        }
        Command::Claim {
            cmd,
            who,
            brain: path,
            passphrase: pp,
        } => {
            let (agent, role) = if matches!(
                cmd,
                ClaimCmd::Take { .. } | ClaimCmd::Renew { .. } | ClaimCmd::Release { .. }
            ) {
                who.resolve_for_write()?
            } else {
                who.resolve()?
            };
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "claim").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
            }
            let writes = matches!(
                cmd,
                ClaimCmd::Take { .. } | ClaimCmd::Renew { .. } | ClaimCmd::Release { .. }
            );
            if writes {
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let ttl = |t: &Option<String>| t.as_deref().map(parse_ttl).transpose();
            let lost = |topic: &str| {
                format!(
                    "lost: the claim on {topic:?} lapsed or another agent holds it; don't take                      an irreversible step on it"
                )
            };
            let when = |t: i64| export::rfc3339(t);
            let out: std::result::Result<(), String> = match &cmd {
                ClaimCmd::Take { topic, ttl: t } => match db.claim(topic, ttl(t)?).map_err(fmt)? {
                    mnemo_engine::ClaimOutcome::Claimed { token, expires_at } => {
                        println!("claimed\t{token}\t{}", when(expires_at));
                        Ok(())
                    }
                    mnemo_engine::ClaimOutcome::HeldBy {
                        agent: a,
                        expires_at,
                    } => Err(format!(
                        "{topic:?} is held by {a} until {}",
                        when(expires_at)
                    )),
                },
                ClaimCmd::Renew {
                    topic,
                    token,
                    ttl: t,
                } => match db.renew(topic, token.get(), ttl(t)?).map_err(fmt)? {
                    mnemo_engine::ClaimStatus::Held { expires_at } => {
                        println!("held until {}", when(expires_at));
                        Ok(())
                    }
                    _ => Err(lost(topic)),
                },
                ClaimCmd::Release { topic, token } => {
                    match db.release(topic, token.get()).map_err(fmt)? {
                        mnemo_engine::ClaimStatus::Released => {
                            println!("released");
                            Ok(())
                        }
                        _ => Err(lost(topic)),
                    }
                }
                ClaimCmd::Check { topic, token } => {
                    match db.check_claim(topic, token.get()).map_err(fmt)? {
                        mnemo_engine::ClaimStatus::Held { expires_at } => {
                            println!("held until {}", when(expires_at));
                            Ok(())
                        }
                        _ => Err(lost(topic)),
                    }
                }
                ClaimCmd::Who { format } => {
                    let rows = db.who().map_err(fmt)?;
                    let alive = |a: mnemo_engine::Alive| match a {
                        mnemo_engine::Alive::Yes => "yes",
                        mnemo_engine::Alive::No => "no",
                        mnemo_engine::Alive::Unknown => "unknown",
                    };
                    let json = |p: &mnemo_engine::Presence| {
                        serde_json::json!({
                            "agent": p.agent, "role": p.role, "tool": p.tool,
                            "last_active": p.last_active, "alive": alive(p.alive),
                            "claims": p.claims,
                            "waiter": p.waiter,
                            "cooldown_remaining_secs": p.cooldown_remaining_secs,
                            "wakes_in_hour": p.wakes_in_hour,
                            "wake_per_hour": mnemo_engine::WAKE_PER_HOUR,
                        })
                    };
                    match format {
                        OutputFormat::Json => println!(
                            "{}",
                            serde_json::Value::Array(rows.iter().map(json).collect())
                        ),
                        OutputFormat::Jsonl => {
                            for p in &rows {
                                println!("{}", json(p));
                            }
                        }
                        OutputFormat::Table => {
                            if rows.is_empty() {
                                println!("no agents yet");
                            }
                            for p in &rows {
                                let waiter_col = match &p.waiter {
                                    Some(w) if p.cooldown_remaining_secs > 0 => format!(
                                        "  waiter {} (pid {}, cd {}s)",
                                        w.state, w.pid, p.cooldown_remaining_secs
                                    ),
                                    Some(w) => format!("  waiter {} (pid {})", w.state, w.pid),
                                    None if p.cooldown_remaining_secs > 0 => {
                                        format!("  cd {}s", p.cooldown_remaining_secs)
                                    }
                                    None => String::new(),
                                };
                                println!(
                                    "{}  role {}  {}  alive {}  last active {}{}{}",
                                    p.agent,
                                    p.role.as_deref().unwrap_or("-"),
                                    p.tool.as_deref().unwrap_or("-"),
                                    alive(p.alive),
                                    when(p.last_active),
                                    if p.claims.is_empty() {
                                        String::new()
                                    } else {
                                        format!("  holds {}", p.claims.join(", "))
                                    },
                                    waiter_col,
                                );
                            }
                        }
                    }
                    Ok(())
                }
            };
            db.flush_noting()?;
            out?;
        }
        Command::Post {
            to,
            subject,
            body,
            refs,
            conversation,
            who,
            brain: path,
            passphrase: pp,
        } => {
            let (agent, role) = who.resolve_for_write()?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "post").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let m = db
                .post(
                    &to,
                    &subject,
                    &body,
                    &refs,
                    conversation.as_deref(),
                    agent.as_deref(),
                    role.as_deref(),
                )
                .map_err(fmt)?;
            db.flush_noting()?;
            println!("{}\thop {}", m.id, m.hops);
        }
        Command::Inbox {
            path,
            all,
            visibility,
            prune,
            days,
            format,
            who,
            passphrase: pp,
        } => {
            let (agent, role) = who.resolve()?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "inbox").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            if prune {
                let n = db.prune_messages(i64::from(days) * 86_400).map_err(fmt)?;
                db.flush_noting()?;
                println!("pruned {n} acked message{}", if n == 1 { "" } else { "s" });
                return Ok(());
            }
            if agent.is_none() && role.is_none() {
                eprintln!("mnemo: no MNEMO_AGENT or --as: showing only messages to `all`");
            }
            let msgs = db
                .inbox_in(
                    agent.as_deref(),
                    role.as_deref(),
                    !all,
                    mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?,
                )
                .map_err(fmt)?;
            let unseen: Vec<mnemo_engine::Ulid> = msgs.iter().map(|m| m.id).collect();
            db.mark_seen(&unseen).map_err(fmt)?;
            db.flush_noting()?;
            match format {
                OutputFormat::Json => println!(
                    "{}",
                    serde_json::Value::Array(msgs.iter().map(message_json).collect())
                ),
                OutputFormat::Jsonl => {
                    for m in &msgs {
                        println!("{}", message_json(m));
                    }
                }
                OutputFormat::Table => {
                    if msgs.is_empty() {
                        println!("no messages");
                    }
                    for m in &msgs {
                        print_message(m);
                    }
                }
            }
        }
        Command::Ack {
            path,
            id,
            note,
            who,
            passphrase: pp,
        } => {
            let (agent, role) = who.resolve()?;
            let id = id.unwrap_or_default();
            let ulid = parse_ulid(&id)?;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "ack").map_err(fmt)?;
            note_mistagged(&mut db);
            if agent.is_some() {
                db.set_author(agent.clone());
                let _ = db.touch_presence(role.as_deref(), Some("cli"));
            }
            let outcome = db
                .ack(&ulid, note.as_deref(), agent.as_deref())
                .map_err(fmt)?;
            db.flush_noting()?;
            let s = match outcome {
                mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                _ => "acked",
            };
            println!("{id}\t{s}");
        }
        Command::DefaultAgent {
            path,
            set,
            clear,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            if set.is_none() && !clear {
                let mut db = open_r(&path, &pp).map_err(fmt)?;
                match db.default_agent().map_err(fmt)? {
                    Some(a) => println!("{a}"),
                    None => println!("(none: writes that name no agent go to `default`)"),
                }
            } else {
                let mut db = open_w(&path, &pp, "default-agent").map_err(fmt)?;
                let outcome = db.set_default_agent(set.as_deref()).map_err(fmt)?;
                db.flush_noting()?;
                let what = set.as_deref().unwrap_or("(none)");
                match outcome {
                    mnemo_engine::WriteOutcome::Unchanged => println!("{what}\tunchanged"),
                    _ => println!("{what}\tupdated"),
                }
            }
        }
        Command::Demo { path } => demo(&path).map_err(fmt)?,
        Command::Update {
            path,
            id,
            text,
            fresh,
            importance,
            metadata,
            ttl_secs,
            expires,
            clear_ttl,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            attach,
            brain,
            passphrase: pp,
        } => {
            let path = resolve_write_target_path(&path, &attach, brain.as_deref())?;
            use mnemo_engine::{MemoryPatch, WriteOutcome};
            let pp = secret_for(&path, &pp, &None)?;
            let id = id.unwrap_or_default();
            let ulid = parse_ulid(&id)?;

            let mut patch = MemoryPatch::default();
            if let Some(i) = importance {
                patch.importance = Some(i);
            }
            let keys = fresh.keys(None, true)?;
            if !keys.is_empty() {
                patch.caller_keys = Some(keys);
            }
            if let Some(meta_str) = metadata {
                let parsed: serde_json::Value = serde_json::from_str(&meta_str)
                    .map_err(|e| format!("invalid --metadata JSON: {e}"))?;
                let obj = parsed
                    .as_object()
                    .ok_or_else(|| "--metadata must be a JSON object".to_string())?;
                patch.metadata = Some(obj.clone());
            }
            if clear_ttl {
                patch.ttl_secs = Some(None);
            } else if let Some(exp) = expires {
                let secs = mnemo_engine::parse_duration_secs(&exp)
                    .map_err(|e| format!("--expires: {e}"))?;
                patch.ttl_secs = Some(Some(secs));
            } else if let Some(ttl) = ttl_secs {
                patch.ttl_secs = Some(Some(ttl));
            }

            let (mut db, mut outcome) = match text {
                Some(t) => {
                    // 12.4: embed first, then take the write lock. 12.3 step
                    // 5: with no `--embed-cmd`, the built-in embedder.
                    match embed_first(
                        &path,
                        embed_cmd.as_deref(),
                        embed_name.as_deref(),
                        embed_normalize,
                        embed_timeout,
                        embed_query.as_deref().unwrap_or_default(),
                        &[t.as_str()],
                    )? {
                        Some((embedder, mut vectors)) => {
                            let vector = vectors.pop().ok_or_else(|| {
                                "embedder returned no vector for the input text".to_string()
                            })?;
                            let mut db = open_w(&path, &pp, "update").map_err(fmt)?;
                            db.set_embedder(embedder).map_err(fmt)?;
                            // As `update_text` does, with the vector already made.
                            if vector.len() != db.dimensions() {
                                return Err(fmt(mnemo_engine::MnemoError::DimensionMismatch {
                                    expected: db.dimensions(),
                                    got: vector.len(),
                                }));
                            }
                            patch.content = Some(t);
                            patch.vector = Some(vector);
                            let outcome = db.update(&ulid, patch).map_err(fmt)?;
                            (db, outcome)
                        }
                        None => {
                            let mut db = open_w(&path, &pp, "update").map_err(fmt)?;
                            let embedder = new_embedder(
                                embed_cmd.as_deref(),
                                embed_name.as_deref(),
                                embed_normalize,
                                embed_timeout,
                                embed_query.as_deref().unwrap_or_default(),
                                Some(db.dimensions()),
                            )?;
                            db.set_embedder(embedder).map_err(fmt)?;
                            let outcome = db.update_text(&ulid, &t, patch).map_err(fmt)?;
                            (db, outcome)
                        }
                    }
                }
                None => {
                    let mut db = open_w(&path, &pp, "update").map_err(fmt)?;
                    let outcome = db.update(&ulid, patch).map_err(fmt)?;
                    (db, outcome)
                }
            };
            if let Some(opts) = fresh.confirm_opts(None, "cli") {
                let was_confirmed = db.get(&ulid).ok().is_some_and(|m| {
                    m.metadata
                        .contains_key(mnemo_engine::MNEMO_META_CONFIRMED_AT)
                });
                db.confirm_memory(&ulid.to_string(), opts).map_err(fmt)?;
                if !was_confirmed && outcome == WriteOutcome::Unchanged {
                    outcome = WriteOutcome::Updated;
                }
            }
            db.flush_noting()?;
            let outcome_str = match outcome {
                WriteOutcome::Updated => "updated",
                WriteOutcome::Unchanged => "unchanged",
                // Not reachable on `update`, but keep the match total.
                WriteOutcome::Added => "updated",
                WriteOutcome::Superseded => "updated",
            };
            println!("{id}\t{outcome_str}");
        }
        Command::Confirm {
            path,
            id_or_key,
            from_commit,
            refs,
            by,
            format,
            who,
            passphrase: pp,
        } => {
            let (who_agent, _) = who.resolve()?;
            let effective_by = by
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or(who_agent);
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "confirm").map_err(fmt)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if let Some(sha) = from_commit {
                if !refs.is_empty() {
                    return Err("--ref cannot be combined with --from-commit".into());
                }
                let repo_root = std::env::current_dir()
                    .map_err(|e| format!("failed to read working directory: {e}"))?;
                let promoted = db
                    .confirm_from_commit(&repo_root, &sha, effective_by.as_deref())
                    .map_err(fmt)?;
                db.flush_noting()?;
                if format == "json" {
                    let rows: Vec<_> = promoted
                        .iter()
                        .map(|m| {
                            let state = mnemo_engine::classify_memory(m, now, &[]);
                            serde_json::json!({
                                "id": m.id.to_string(),
                                "key": m.metadata.get(mnemo_engine::MNEMO_META_KEY).and_then(|v| v.as_str()),
                                "epistemic": state.label(),
                                "badge": state.badge(),
                                "confirmed_at": m.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_AT).and_then(|v| v.as_i64()),
                                "confirmed_by": m.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_BY).and_then(|v| v.as_str()),
                                "confirmed_via": m.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_VIA).and_then(|v| v.as_str()),
                                "refs": m.metadata.get(mnemo_engine::MNEMO_META_REFS),
                            })
                        })
                        .collect();
                    let doc = serde_json::json!({
                        "commit": sha,
                        "promoted": rows.len(),
                        "records": rows,
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                    );
                } else if promoted.is_empty() {
                    println!("0 records promoted (no Mnemo-Ref trailers in {sha})");
                } else {
                    for m in &promoted {
                        let state = mnemo_engine::classify_memory(m, now, &[]);
                        let key_suffix = m
                            .metadata
                            .get(mnemo_engine::MNEMO_META_KEY)
                            .and_then(|v| v.as_str())
                            .map(|k| format!("\t{k}"))
                            .unwrap_or_default();
                        println!("{}{key_suffix}\t{}", m.id, state.badge());
                    }
                }
            } else {
                let target = id_or_key.ok_or_else(|| {
                    "`confirm` needs `<ID_OR_KEY>` or `--from-commit <SHA>`".to_string()
                })?;
                let mut opts = mnemo_engine::ConfirmOpts::via("cli").refs(refs);
                if let Some(a) = effective_by {
                    opts = opts.by(a);
                }
                let mem = db.confirm_memory(&target, opts).map_err(fmt)?;
                db.flush_noting()?;
                let state = mnemo_engine::classify_memory(&mem, now, &[]);
                if format == "json" {
                    let doc = serde_json::json!({
                        "id": mem.id.to_string(),
                        "key": mem.metadata.get(mnemo_engine::MNEMO_META_KEY).and_then(|v| v.as_str()),
                        "epistemic": state.label(),
                        "badge": state.badge(),
                        "confirmed_at": mem.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_AT).and_then(|v| v.as_i64()),
                        "confirmed_by": mem.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_BY).and_then(|v| v.as_str()),
                        "confirmed_via": mem.metadata.get(mnemo_engine::MNEMO_META_CONFIRMED_VIA).and_then(|v| v.as_str()),
                        "refs": mem.metadata.get(mnemo_engine::MNEMO_META_REFS),
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".into())
                    );
                } else {
                    let key_suffix = mem
                        .metadata
                        .get(mnemo_engine::MNEMO_META_KEY)
                        .and_then(|v| v.as_str())
                        .map(|k| format!("\t{k}"))
                        .unwrap_or_default();
                    println!("{}{key_suffix}\t{}", mem.id, state.badge());
                }
            }
        }
        Command::Why {
            path,
            target,
            as_of,
            between,
            budget,
            format,
            attach,
            key_file,
            passphrase: pp,
        } => {
            let target = target.ok_or_else(|| {
                "`why` needs `<REF_OR_QUERY>`: `mnemo why [PATH] <REF_OR_QUERY>`".to_string()
            })?;
            let mut opts = mnemo_engine::WhyOptions::new(target).budget(budget);
            if let Some(d) = as_of {
                let ts = mnemo_engine::parse_date_ymd(&d).map_err(fmt)?;
                opts = opts.as_of(ts + 86_399);
            }
            if let Some(b) = between {
                let (a, z) = mnemo_engine::parse_between(&b).map_err(fmt)?;
                opts = opts.between(a, z);
            }
            if let Ok(cwd) = std::env::current_dir() {
                opts = opts.workdir(cwd);
            }

            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let specs = attach.resolve_specs(primary_opt)?;
            let report = if !specs.is_empty() {
                let wopts = wait_opts();
                let primary_shared = if path.is_empty() {
                    None
                } else {
                    let secret = secret_for(&path, &pp, &key_file)?;
                    Some(
                        open_shared_with_secret(
                            std::path::Path::new(&path),
                            &secret,
                            wopts.clone(),
                        )
                        .map_err(fmt)?,
                    )
                };
                let mut set = mnemo_engine::BrainSet::new(primary_shared).map_err(fmt)?;
                for spec in &specs {
                    set.attach_with_resolver(
                        spec.clone(),
                        |p| resolve_attached_secret(p, &pp, &key_file),
                        wopts.clone(),
                    )
                    .map_err(fmt)?;
                }
                // RB-026.2: attach compatible built-in embedder when ready so
                // Stage 2 natural-language `why` queries use hybrid scoring.
                if builtin_ready() {
                    if let Ok(emb) = builtin_embedder() {
                        let recorded = set
                            .primary_mut()
                            .and_then(|p| p.read(|db| db.embedder_identity()).ok().flatten())
                            .or_else(|| {
                                set.attached_mut().iter_mut().find_map(|a| {
                                    a.handle_mut().and_then(|h| {
                                        h.read(|db| db.embedder_identity()).ok().flatten()
                                    })
                                })
                            });
                        if recorded.as_ref() == Some(&emb.identity()) {
                            set.set_embedder(std::sync::Arc::from(emb));
                        }
                    }
                }
                set.why(&opts).map_err(fmt)?
            } else {
                let secret = secret_for(&path, &pp, &key_file)?;
                let mut db = open_ro(&path, &secret).map_err(fmt)?;
                if builtin_ready() {
                    if let Ok(emb) = builtin_embedder() {
                        if db.embedder_identity().ok().flatten().as_ref() == Some(&emb.identity()) {
                            let _ = db.set_embedder(emb);
                        }
                    }
                }
                db.why(&opts).map_err(fmt)?
            };

            if format == "json" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                let (rendered, _) = report.render_text(budget);
                let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
                let styled = rendered
                    .replace("[Fact", &pen.paint(term::Tone::Teal, "[Fact"))
                    .replace("[Unknown", &pen.paint(term::Tone::Amber, "[Unknown"))
                    .replace(
                        "[Hypothesis]",
                        &pen.paint(term::Tone::Amber, "[Hypothesis]"),
                    )
                    .replace(
                        "[Unconfirmed]",
                        &pen.paint(term::Tone::Dim, "[Unconfirmed]"),
                    )
                    .replace(
                        "[Stale | drifted]",
                        &pen.paint(term::Tone::Amber, "[Stale | drifted]"),
                    )
                    .replace("[Superseded]", &pen.paint(term::Tone::Dim, "[Superseded]"));
                print!("{styled}");
            }
        }
        Command::Brief {
            path,
            from_export,
            since,
            ref_prefix,
            mut files,
            changed_files,
            diff,
            pr,
            budget,
            format,
            key_file,
            passphrase: pp,
        } => {
            if let Some(ref cf) = changed_files {
                let raw = if cf == "-" {
                    use std::io::Read;
                    let mut buf = String::new();
                    std::io::stdin()
                        .read_to_string(&mut buf)
                        .map_err(|e| format!("reading --changed-files from stdin: {e}"))?;
                    buf
                } else {
                    std::fs::read_to_string(cf)
                        .map_err(|e| format!("reading --changed-files '{cf}': {e}"))?
                };
                for line in raw.lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        files.push(trimmed.to_string());
                    }
                }
            }
            let mut opts = mnemo_engine::BriefOptions::default().pr(pr).budget(budget);
            if let Some(s) = since {
                opts = opts.since(s);
            }
            if let Some(r) = ref_prefix {
                opts = opts.ref_prefix(r);
            }
            if !files.is_empty() {
                opts = opts.files(files);
            }
            if let Some(d) = diff {
                opts = opts.diff(d);
            }
            if let Ok(cwd) = std::env::current_dir() {
                opts = opts.workdir(cwd);
            }
            let report = if let Some(export_src) = from_export {
                if !path.is_empty() {
                    return Err(
                        "`mnemo brief --from-export <PATH>` cannot be combined with a positional .mnemo PATH"
                            .into(),
                    );
                }
                mnemo_engine::brief_from_export(&export_src, &opts).map_err(fmt)?
            } else {
                let secret = secret_for(&path, &pp, &key_file)?;
                let mut db = open_ro(&path, &secret).map_err(fmt)?;
                db.brief(&opts).map_err(fmt)?
            };
            if format == "json" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                let (rendered, _) = report.render_markdown(budget);
                print!("{rendered}");
            }
        }
        Command::Commit {
            path,
            from_json,
            dry_run,
            event_id,
            message,
            format,
            key_file,
            passphrase: pp,
        } => {
            let raw = if from_json == "-" {
                use std::io::Read;
                let mut buf = String::new();
                std::io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|e| format!("reading commit JSON from stdin: {e}"))?;
                buf
            } else {
                std::fs::read_to_string(&from_json)
                    .map_err(|e| format!("reading {from_json}: {e}"))?
            };
            let parsed: serde_json::Value =
                serde_json::from_str(&raw).map_err(|e| format!("commit JSON parse error: {e}"))?;
            let secret = secret_for(&path, &pp, &key_file)?;
            let mut db = if dry_run {
                open_ro(&path, &secret).map_err(fmt)?
            } else {
                open_rw(&path, &secret, "commit").map_err(fmt)?
            };
            if builtin_ready() {
                if let Ok(emb) = builtin_embedder() {
                    let stored = db.embedder_identity().ok().flatten();
                    if stored.is_none() || stored.as_ref() == Some(&emb.identity()) {
                        let _ = db.set_embedder(emb);
                    }
                }
            }
            let default_agent = db.default_agent().map_err(fmt)?;
            let mut batch =
                mnemo_engine::parse_commit_batch_json(&parsed, default_agent.as_deref(), "cli")
                    .map_err(fmt)?;
            if dry_run {
                batch.dry_run = true;
            }
            if let Some(eid) = event_id {
                batch.event_id = Some(eid);
            }
            if let Some(msg) = message {
                batch.commit_message = Some(msg);
            }
            let report = db.commit_deltas(batch).map_err(fmt)?;
            if format == "json" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
                );
            } else {
                let mode = if report.already_applied {
                    "already_applied"
                } else if report.dry_run {
                    "dry-run"
                } else {
                    "committed"
                };
                let mut header = format!(
                    "{mode}: facts added={} superseded={} unchanged={}  essence applied={} unchanged={}  turns added={} skipped={}",
                    report.facts_added,
                    report.facts_superseded,
                    report.facts_unchanged,
                    report.essence_ops_applied,
                    report.essence_ops_unchanged,
                    report.turns_added,
                    report.turns_skipped,
                );
                if let Some(txn) = report.txn_id {
                    header.push_str(&format!("  txn_id={txn}"));
                }
                if let Some(eid) = &report.event_id {
                    header.push_str(&format!("  event_id={eid}"));
                }
                if let Some(msg) = &report.commit_message {
                    header.push_str(&format!("  message={msg:?}"));
                }
                println!("{header}");
                for fo in &report.fact_outcomes {
                    let key_s = fo.key.as_deref().unwrap_or("<unkeyed>");
                    let id_s = fo.id.as_deref().unwrap_or("-");
                    let conf_s = if fo.confirmed { " [Fact]" } else { "" };
                    println!("  {:<10}  {key_s}  {id_s}{conf_s}", fo.outcome);
                }
            }
        }
        Command::History {
            path,
            key,
            agent,
            shared,
            format,
            visibility,
            passphrase: pp,
        } => {
            let vis = mnemo_engine::VisibilitySet::parse(&visibility).map_err(fmt)?;
            use mnemo_engine::KeyScope;
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            // v0.8.1 bugfix: default slot matches keyed remember with
            // the same arguments. No `--shared`, no `--agent` → default
            // agent's private slot.
            let scope = if shared {
                KeyScope::Shared
            } else {
                // 13a (AGENT-DEFAULT): no `--agent`, the brain's default.
                match agent.or(db.default_agent().map_err(fmt)?) {
                    Some(a) => KeyScope::Private(a),
                    None => KeyScope::private_default(),
                }
            };
            // RB-013.2: each version's state first, then the levels shown,
            // so a hidden live version never makes an older one look live.
            let chain: Vec<_> = db
                .history_in(&key, scope)
                .map_err(fmt)?
                .into_iter()
                .enumerate()
                .map(|(i, m)| (if i == 0 { "live" } else { "superseded" }, m))
                .filter(|(_, m)| vis.shows(m))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(state, m)| {
                    let eid = m
                        .metadata
                        .get(mnemo_engine::MNEMO_META_EVENT_ID)
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let cmsg = m
                        .metadata
                        .get(mnemo_engine::MNEMO_META_COMMIT_MESSAGE)
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let siblings = match eid.as_deref() {
                        Some(id) => db
                            .event_sibling_keys(id, Some(&key), vis)
                            .unwrap_or_default(),
                        None => Vec::new(),
                    };
                    (state, m, eid, cmsg, siblings)
                })
                .collect();
            match format {
                OutputFormat::Table => {
                    if chain.is_empty() {
                        println!("no history for key={key}");
                    } else {
                        for (state, m, eid, cmsg, siblings) in chain.iter() {
                            let mut extra = String::new();
                            if let Some(id) = eid {
                                extra.push_str(&format!("  event={id}"));
                            }
                            if let Some(msg) = cmsg {
                                extra.push_str(&format!("  msg={msg:?}"));
                            }
                            if !siblings.is_empty() {
                                extra.push_str(&format!("  coupled=[{}]", siblings.join(", ")));
                            }
                            println!(
                                "{state:<10} {id}  created_at={ct}  {content}{extra}",
                                id = m.id,
                                ct = m.created_at,
                                content = truncate(&m.content, 80),
                            );
                        }
                    }
                }
                OutputFormat::Json => {
                    let arr: Vec<_> = chain
                        .iter()
                        .map(|(state, m, eid, cmsg, siblings)| {
                            let mut v = memory_to_json(m, false);
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert(
                                    "state".into(),
                                    serde_json::Value::String((*state).into()),
                                );
                                if let Some(id) = eid {
                                    obj.insert(
                                        "event_id".into(),
                                        serde_json::Value::String(id.clone()),
                                    );
                                }
                                if let Some(msg) = cmsg {
                                    obj.insert(
                                        "commit_message".into(),
                                        serde_json::Value::String(msg.clone()),
                                    );
                                }
                                if !siblings.is_empty() {
                                    obj.insert(
                                        "coupled_keys".into(),
                                        serde_json::Value::Array(
                                            siblings
                                                .iter()
                                                .cloned()
                                                .map(serde_json::Value::String)
                                                .collect(),
                                        ),
                                    );
                                }
                            }
                            v
                        })
                        .collect();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(
                            &serde_json::json!({ "count": arr.len(), "chain": arr }),
                        )
                        .unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Jsonl => {
                    for (state, m, eid, cmsg, siblings) in chain.iter() {
                        let mut v = memory_to_json(m, false);
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert("state".into(), serde_json::Value::String((*state).into()));
                            if let Some(id) = eid {
                                obj.insert(
                                    "event_id".into(),
                                    serde_json::Value::String(id.clone()),
                                );
                            }
                            if let Some(msg) = cmsg {
                                obj.insert(
                                    "commit_message".into(),
                                    serde_json::Value::String(msg.clone()),
                                );
                            }
                            if !siblings.is_empty() {
                                obj.insert(
                                    "coupled_keys".into(),
                                    serde_json::Value::Array(
                                        siblings
                                            .iter()
                                            .cloned()
                                            .map(serde_json::Value::String)
                                            .collect(),
                                    ),
                                );
                            }
                        }
                        println!(
                            "{}",
                            serde_json::to_string(&v).unwrap_or_else(|_| "{}".into())
                        );
                    }
                }
            }
        }
        Command::Thread { cmd } => handle_thread_cmd(cmd)?,
        Command::Essence { cmd } => handle_essence_cmd(cmd)?,
        Command::Snapshots {
            cmd,
            path,
            passphrase: pp,
        } => match cmd {
            None => {
                let pp = secret_for(&path, &pp, &None)?;
                let db = open_r(&path, &pp).map_err(fmt)?;
                let snaps = db.snapshots();
                if snaps.is_empty() {
                    println!("no snapshots yet (nothing has been flushed)");
                } else {
                    println!("{:<8}  {:<12}  committed (unix)", "txn", "memories");
                    for s in snaps {
                        println!("{:<8}  {:<12}  {}", s.txn_id, s.memory_count, s.created_at);
                    }
                }
            }
            Some(SnapshotsCmd::Diff {
                path: diff_path,
                txn_a,
                txn_b,
                include_private,
                format,
                passphrase: diff_pp,
            }) => {
                let a: u64 = txn_a
                    .parse()
                    .map_err(|_| format!("invalid TXN_A {txn_a:?}: expected a transaction id"))?;
                let b_str = txn_b.unwrap_or_default();
                let b: u64 = b_str
                    .parse()
                    .map_err(|_| format!("invalid TXN_B {b_str:?}: expected a transaction id"))?;
                let pp = secret_for(&diff_path, &diff_pp.or(pp), &None)?;
                let mut db = open_r(&diff_path, &pp).map_err(fmt)?;
                let diff = db.snapshot_diff(a, b, include_private).map_err(fmt)?;
                match format {
                    OutputFormat::Json => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&diff).unwrap_or_else(|_| "{}".into())
                        );
                    }
                    OutputFormat::Jsonl => {
                        for e in &diff.entries {
                            println!("{}", serde_json::to_string(e).unwrap_or_default());
                        }
                    }
                    OutputFormat::Table => {
                        let pen = term::Pen::for_stdout(term::stdout_is_tty(), None);
                        println!(
                            "{} snapshot diff txn {} -> {}: +{} added, ~{} modified, >{} superseded, -{} deleted{}",
                            pen.glyph_str(term::Glyph::Active),
                            diff.txn_a,
                            diff.txn_b,
                            diff.added,
                            diff.modified,
                            diff.superseded,
                            diff.deleted,
                            if diff.private_omitted > 0 {
                                format!(
                                    ", {} private omitted (pass --include-private to show)",
                                    diff.private_omitted
                                )
                            } else {
                                String::new()
                            }
                        );
                        for e in &diff.entries {
                            let (sym, tone) = match e.change {
                                mnemo_engine::SnapshotDiffKind::Added => ("+", term::Tone::Teal),
                                mnemo_engine::SnapshotDiffKind::Modified => {
                                    ("~", term::Tone::Amber)
                                }
                                mnemo_engine::SnapshotDiffKind::Superseded => {
                                    (">", term::Tone::Dim)
                                }
                                mnemo_engine::SnapshotDiffKind::Deleted => {
                                    ("-", term::Tone::Crimson)
                                }
                            };
                            let key_str = e
                                .key_or_slug
                                .as_deref()
                                .map(|k| format!(" [{k}]"))
                                .unwrap_or_default();
                            println!(
                                "  {} {}  {:<8}{}  {}",
                                pen.paint(tone, sym),
                                pen.paint(term::Tone::Dim, &e.id.to_string()),
                                e.kind,
                                key_str,
                                e.snippet
                            );
                        }
                    }
                }
            }
        },
        Command::Restore {
            path,
            to_txn,
            to_time,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "restore").map_err(fmt)?;
            let info = match (to_txn, to_time) {
                (Some(txn), _) => db.restore_to(txn).map_err(fmt)?,
                (None, Some(t)) => db.restore_to_time(t).map_err(fmt)?,
                (None, None) => return Err("restore needs --to-txn or --to-time".to_string()),
            };
            println!(
                "restored {path} to snapshot txn {} ({} memories)",
                info.txn_id, info.memory_count
            );
        }
        Command::Serve {
            path,
            mcp,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            shared: _,
            exclusive,
            allow_network_fs,
            attach,
        } => {
            if !mcp {
                return Err("serve requires --mcp today (other transports may come later)".into());
            }
            let primary_opt = (!path.is_empty()).then(|| std::path::Path::new(&path));
            let attached_specs = attach.resolve_specs(primary_opt)?;
            // The MCP server finds its secret itself, through the key-source
            // chain with no prompt (12.3) — passing `passphrase()` here would
            // open a TTY prompt and break the
            // stdio JSON-RPC handshake. Stderr is safe for diagnostics.
            // v0.21.2 (REV-022.3): when `path` is empty here, `resolve_brain_arg`
            // found no project brain for a pathless `serve --mcp` (no `-C`):
            // start in Unbound (lazy) state so the handshake succeeds and
            // binds via MCP `roots/list`.
            let resolved = if path.is_empty() {
                None
            } else {
                Some(serve_path(&path)?)
            };
            // v0.20 (step 8): shared unless `--exclusive`.
            let shared = (!exclusive).then(|| {
                let mut o = wait_opts();
                o.allow_network_fs = allow_network_fs;
                o
            });
            match (resolved.as_deref(), embed_cmd, embed_name) {
                (Some(p), Some(c), Some(n)) => {
                    let spec = mnemo_engine::mcp::EmbedSpec {
                        command: c,
                        name: n,
                        normalize: embed_normalize,
                        timeout: std::time::Duration::from_secs(embed_timeout),
                        query_convention: embed_query.unwrap_or_default(),
                    };
                    mnemo_engine::mcp::serve_stdio_with_spec_attached(
                        p,
                        Some(spec),
                        shared,
                        attached_specs,
                    )
                }
                (None, Some(c), Some(n)) => {
                    let spec = mnemo_engine::mcp::EmbedSpec {
                        command: c,
                        name: n,
                        normalize: embed_normalize,
                        timeout: std::time::Duration::from_secs(embed_timeout),
                        query_convention: embed_query.unwrap_or_default(),
                    };
                    mnemo_engine::mcp::serve_stdio_lazy_attached(Some(spec), shared, attached_specs)
                }
                (Some(p), None, None) => serve_builtin(p, shared, attached_specs),
                (None, None, None) => serve_builtin_lazy(shared, attached_specs),
                _ => return Err("--embed-cmd and --embed-name go together".into()),
            }
            .map_err(|e| {
                // v0.20: a bare `serve --mcp` is shared now, so a folder shared
                // mode refuses names the way to the old behaviour too.
                let refused = !exclusive && matches!(e, mnemo_engine::MnemoError::Unsupported(_));
                let msg = fmt(e);
                if refused {
                    format!(
                        "{msg} (serve --mcp is shared by default since v0.20: \
                         --allow-network-fs uses shared mode anyway, \
                         --exclusive holds the file for the server's whole life instead)"
                    )
                } else {
                    msg
                }
            })?;
        }
        Command::Onboard {
            guide,
            format,
            client,
            scope,
            hook_budget,
            yes,
            print,
            no_model,
            undo,
            plugin,
            with_personal,
            personal_rw,
            without_personal,
            attach,
            guardrails,
            no_guardrails,
            start_hook,
            no_start_hook,
            bootstrap,
            no_bootstrap,
            auto_stage,
            no_auto_stage,
            wake,
            brain,
        } => {
            if !guide {
                return onboard::run(onboard::Opts {
                    clients: client,
                    scope,
                    hook_budget,
                    yes,
                    print,
                    no_model,
                    undo,
                    plugin,
                    moved,
                    wake,
                    guardrails: if guardrails {
                        Some(true)
                    } else if no_guardrails {
                        Some(false)
                    } else {
                        None
                    },
                    start_hook: if start_hook {
                        Some(true)
                    } else if no_start_hook {
                        Some(false)
                    } else {
                        None
                    },
                    bootstrap: if bootstrap {
                        Some(true)
                    } else if no_bootstrap {
                        Some(false)
                    } else {
                        None
                    },
                    auto_stage: if auto_stage {
                        Some(true)
                    } else if no_auto_stage {
                        Some(false)
                    } else {
                        None
                    },
                    with_personal,
                    personal_rw,
                    without_personal,
                    attach,
                    brain,
                });
            }
            let text = match format {
                GuideFormat::Markdown => mnemo_engine::guide::markdown(),
                GuideFormat::LlmsTxt => mnemo_engine::guide::llms_txt(),
                GuideFormat::LlmsFull => mnemo_engine::guide::llms_full(),
                GuideFormat::PluginSkill => mnemo_engine::guide::plugin_skill_md(),
            };
            print!("{text}");
        }
        Command::Hook {
            event,
            client,
            budget,
            attach,
            no_auto_stage,
        } => {
            let code = hook::run(hook::Opts {
                event,
                client,
                budget,
                moved,
                attach,
                no_auto_stage,
            });
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Embedder { cmd } => run_embedder(cmd)?,
        Command::Cache { op } => run_cache_op(op)?,
        Command::Workspaces { cmd } => match cmd {
            WorkspacesCmd::List { json } => workspaces_cmd::cmd_workspaces_list(json)?,
            WorkspacesCmd::Unbind { workspace } => {
                workspaces_cmd::cmd_workspaces_unbind(workspace, moved)?
            }
            WorkspacesCmd::Prune { dry_run } => workspaces_cmd::cmd_workspaces_prune(dry_run)?,
        },
        Command::Brain { cmd } => match cmd {
            BrainCmd::Move { dest } => workspaces_cmd::cmd_brain_move(dest, moved)?,
        },
        Command::Mcp {
            cmd:
                McpCmd::Install {
                    client,
                    scope,
                    name,
                    print,
                    yes,
                    attach,
                    path,
                },
        } => mcp_install::run(mcp_install::Install {
            client,
            file: path,
            project: project_brain,
            scope,
            name,
            print,
            yes,
            attach,
        })?,
    }
    Ok(())
}

/// Dispatch a `mnemo cache …` subcommand. Kept out of `run()` to hold
/// the main match down to one line per subcommand.
fn run_cache_op(op: CacheOp) -> std::result::Result<(), String> {
    use mnemo_engine::CachePutOpts;

    match op {
        CacheOp::Get {
            path,
            ns,
            key,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            // Get on a cache is a mutation (bumps access stats) unless
            // the handle is read-only. Use read-write here so the stats
            // update lands durably on the next user-driven flush. A v8
            // file opens read-only (the v8 sunset), so its stats stay.
            let mut db = match open_w(&path, &pp, "cache get") {
                Err(mnemo_engine::MnemoError::FormatTooOld { version: 8 }) => {
                    open_r(&path, &pp).map_err(fmt)?
                }
                other => other.map_err(fmt)?,
            };
            match db.cache_get(&ns, &key).map_err(fmt)? {
                Some(v) => {
                    // Print value to stdout verbatim. If the caller
                    // asked for binary content-type, they can pipe;
                    // the CLI does not decode.
                    use std::io::Write;
                    std::io::stdout()
                        .write_all(&v.value)
                        .map_err(|e| e.to_string())?;
                    // A trailing newline for terminal ergonomics when
                    // the content is text; skip if the value already
                    // ends in one to avoid double-newlines in scripts.
                    if !v.value.ends_with(b"\n") {
                        println!();
                    }
                    // Persist the access-stats bump.
                    db.flush_noting()?;
                }
                None => {
                    return Err(format!("cache miss on ({ns}, {key})"));
                }
            }
        }
        CacheOp::Put {
            path,
            ns,
            key,
            value,
            file,
            content_type,
            ttl,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let bytes = match (value, file) {
                (Some(v), None) => v.into_bytes(),
                (None, Some(f)) => std::fs::read(&f).map_err(|e| format!("read {f}: {e}"))?,
                (Some(_), Some(_)) => {
                    return Err("--value and --file are mutually exclusive".into())
                }
                (None, None) => {
                    return Err("cache put needs --value <string> or --file <path>".into())
                }
            };
            let opts = CachePutOpts {
                content_type,
                ttl_secs: ttl,
                cost_hint_ms: None,
            };
            let mut db = open_w(&path, &pp, "cache put").map_err(fmt)?;
            db.cache_put(&ns, &key, &bytes, opts).map_err(fmt)?;
            db.flush_noting()?;
            println!("cached {} bytes at ({ns}, {key})", bytes.len());
        }
        CacheOp::Delete {
            path,
            ns,
            key,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "cache delete").map_err(fmt)?;
            db.cache_delete(&ns, &key).map_err(fmt)?;
            db.flush_noting()?;
            println!("deleted ({ns}, {key}) (space reclaimed on next compact)");
        }
        CacheOp::Stats {
            path,
            ns,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            // Read-only handle is fine — stats is a pure scan.
            let db = open_r(&path, &pp).map_err(fmt)?;
            let s = db.cache_stats(ns.as_deref());
            let obj = serde_json::json!({
                "namespace": ns,
                "entries": s.entries,
                "bytes": s.bytes,
                "hits": s.hits,
                "misses": s.misses,
                "hit_rate": s.hit_rate,
                "evictions": s.evictions,
            });
            println!("{}", serde_json::to_string_pretty(&obj).unwrap());
        }
        CacheOp::Purge {
            path,
            ns,
            expired,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "cache purge").map_err(fmt)?;
            let n = db.cache_purge(ns.as_deref(), expired).map_err(fmt)?;
            db.flush_noting()?;
            println!("purged {n} entr{}", if n == 1 { "y" } else { "ies" });
        }
    }
    Ok(())
}

/// Build a [`Memory`] from one JSONL line.
fn memory_from_json(line: &str) -> std::result::Result<Memory, String> {
    use serde_json::Value;
    let v: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
    let content = v
        .get("content")
        .and_then(Value::as_str)
        .ok_or("missing string field 'content'")?;
    let vec_json = v
        .get("vector")
        .and_then(Value::as_array)
        .ok_or("missing array field 'vector'")?;
    let vector: Vec<f32> = vec_json
        .iter()
        .map(|x| {
            x.as_f64()
                .map(|f| f as f32)
                .ok_or("vector element not a number")
        })
        .collect::<std::result::Result<_, _>>()?;
    let mt = v
        .get("memory_type")
        .and_then(Value::as_str)
        .and_then(MemoryType::parse)
        .unwrap_or(MemoryType::Semantic);
    let mut m = Memory::new(content, mt, vector);
    if let Some(a) = v.get("agent_id").and_then(Value::as_str) {
        m = m.with_agent(a);
    }
    if let Some(i) = v.get("importance").and_then(Value::as_f64) {
        m = m.with_importance(i as f32);
    }
    Ok(m)
}

fn fmt(e: mnemo_engine::MnemoError) -> String {
    // 12.3: a wrong secret names where it came from, and the next source of
    // the same kind that's present (no fall-through).
    if matches!(e, mnemo_engine::MnemoError::WrongPassphrase) {
        if let Some((src, next)) = SOURCE.get() {
            return match next {
                Some(n) => format!("{e} (the secret came from {src}; without it, {n} comes next)"),
                None => format!("{e} (the secret came from {src})"),
            };
        }
    }
    e.to_string()
}

/// Phase 12.7a: handle `mnemo thread {ingest|export|forget}`. Split
/// into its own function because the three subcommands share nothing
/// with the top-level dispatch beyond passphrase resolution.
/// 12.4: ingest `turns` into `thread`: plan under a short read (which turns
/// are new, and the chunk texts), embed them with no lock held, then write
/// the vectors under the write lock. If another process ingested in
/// between, the plan is made again under the lock and only the texts that
/// weren't embedded yet are embedded there. `make_embedder` gets the
/// brain's width. Used by `thread ingest` and the hooks (12.2).
fn ingest_turns(
    path: &str,
    pp: &inspect::Secret,
    thread: &str,
    turns: &[mnemo_engine::ThreadTurn],
    op: &str,
    make_embedder: impl FnOnce(usize) -> std::result::Result<Box<dyn mnemo_engine::Embedder>, String>,
) -> std::result::Result<mnemo_engine::IngestReport, String> {
    // 12.4: plan under a short read (which turns are new, and the
    // chunk texts), embed them with no lock held, then write the
    // vectors under the write lock. If another process ingested in
    // between, the plan is made again under the lock and only the
    // texts that weren't embedded yet are embedded there.
    let (texts, dimensions) = {
        let mut db = open_r(path, pp).map_err(fmt)?;
        (
            db.ingest_thread_texts(thread, turns).map_err(fmt)?,
            db.dimensions(),
        )
    };
    let embedder = make_embedder(dimensions)?;
    let pre: Vec<Vec<f32>> = if texts.is_empty() {
        Vec::new()
    } else {
        use mnemo_engine::Embedder;
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        embedder.embed(&refs).map_err(fmt)?
    };
    let mut db = open_w(path, pp, op).map_err(fmt)?;
    db.set_embedder(embedder).map_err(fmt)?;
    let now = db.ingest_thread_texts(thread, turns).map_err(fmt)?;
    let report = if now == texts {
        db.ingest_thread_with_vectors(thread, turns, &pre)
            .map_err(fmt)?
    } else {
        let mut have: std::collections::HashMap<&str, &Vec<f32>> =
            texts.iter().map(String::as_str).zip(pre.iter()).collect();
        let missing: Vec<&str> = now
            .iter()
            .map(String::as_str)
            .filter(|t| !have.contains_key(t))
            .collect();
        let extra = if missing.is_empty() {
            Vec::new()
        } else {
            db.embedder()
                .ok_or_else(|| "no embedder registered".to_string())?
                .embed(&missing)
                .map_err(fmt)?
        };
        for (t, v) in missing.iter().zip(extra.iter()) {
            have.insert(t, v);
        }
        let vectors = now
            .iter()
            .map(|t| have.get(t.as_str()).map(|v| (*v).clone()))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "embedder returned too few vectors".to_string())?;
        db.ingest_thread_with_vectors(thread, turns, &vectors)
            .map_err(fmt)?
    };
    db.flush_noting()?;
    Ok(report)
}

fn handle_thread_cmd(cmd: ThreadCmd) -> std::result::Result<(), String> {
    use mnemo_engine::{read_transcript_with, TranscriptFormat};
    use std::io::{Read, Write};
    match cmd {
        ThreadCmd::Ingest {
            path,
            thread,
            transcript,
            format,
            tool_results,
            redact,
            embed_cmd,
            embed_name,
            embed_normalize,
            embed_query,
            embed_timeout,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let fmt_enum = TranscriptFormat::parse(&format).ok_or_else(|| {
                format!(
                    "unknown --format '{format}' (want 'jsonl', 'claude-code-jsonl' or \
                     'antigravity-jsonl')"
                )
            })?;
            // Read the transcript (stdin with `-`, else the file).
            let opts = mnemo_engine::TranscriptOptions {
                tool_results: tool_results.into(),
                lenient: false,
            };
            let mut turns = if transcript == "-" {
                let mut buf = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("reading stdin: {e}"))?;
                read_transcript_with(&buf[..], fmt_enum, opts).map_err(fmt)?
            } else {
                let file = std::fs::File::open(&transcript)
                    .map_err(|e| format!("opening {transcript}: {e}"))?;
                read_transcript_with(file, fmt_enum, opts).map_err(fmt)?
            };
            if redact {
                let counts = hook::redact_turns(&mut turns);
                if let Some(line) = hook::redaction_note(&counts) {
                    eprintln!("{line}");
                }
            }

            let report =
                ingest_turns(&path, &pp, &thread, &turns, "thread ingest", |dimensions| {
                    new_embedder(
                        embed_cmd.as_deref(),
                        embed_name.as_deref(),
                        embed_normalize,
                        embed_timeout,
                        embed_query.as_deref().unwrap_or_default(),
                        Some(dimensions),
                    )
                })?;
            println!(
                "thread {thread}: added {added} record(s) ({chunked} chunked, {truncated} truncated); \
                 skipped {skipped} already-stored turn(s)",
                added = report.added_records,
                chunked = report.chunked_turns,
                truncated = report.truncated_turns,
                skipped = report.skipped_existing_turns,
            );
            Ok(())
        }
        ThreadCmd::Export {
            path,
            thread,
            output,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            // 12.7d: the shared ingest-shape export (seq order, chunks
            // joined), so the JSONL matches Python and MCP `thread_export`
            // and re-ingests cleanly.
            let turns = db.thread_export_turns(&thread).map_err(fmt)?;
            let lines: Vec<String> = turns
                .iter()
                .map(|t| serde_json::to_string(&t.to_json()).unwrap_or_else(|_| "{}".into()))
                .collect();
            let body = lines.join("\n") + "\n";
            match output {
                Some(p) => {
                    let mut f =
                        std::fs::File::create(&p).map_err(|e| format!("opening {p}: {e}"))?;
                    f.write_all(body.as_bytes())
                        .map_err(|e| format!("writing {p}: {e}"))?;
                    println!(
                        "exported {} turn(s) from thread '{thread}' to {p}",
                        turns.len()
                    );
                }
                None => {
                    print!("{body}");
                }
            }
            Ok(())
        }
        ThreadCmd::Forget {
            path,
            thread,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "thread forget").map_err(fmt)?;
            let n = db.thread_forget(&thread).map_err(fmt)?;
            db.flush_noting()?;
            println!(
                "forgot {n} record(s) in thread '{thread}' (run `mnemo compact {path}` to reclaim space)"
            );
            Ok(())
        }
        ThreadCmd::Start {
            path,
            new,
            from,
            passphrase: pp,
        } => {
            let new = new.unwrap_or_default();
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_w(&path, &pp, "thread start").map_err(fmt)?;
            let id = db.thread_start(&new, &from).map_err(fmt)?;
            db.flush_noting()?;
            println!(
                "thread '{new}' continues from '{from}' (link record {id}; try `mnemo essence {path} --thread {new}`)"
            );
            Ok(())
        }
        ThreadCmd::List {
            path,
            limit,
            format,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let rows = db.thread_list(limit).map_err(fmt)?;
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into())
                    );
                }
                OutputFormat::Jsonl => {
                    for r in &rows {
                        println!("{}", serde_json::to_string(r).unwrap_or_default());
                    }
                }
                OutputFormat::Table => {
                    if rows.is_empty() {
                        println!("no archived threads");
                    } else {
                        for r in &rows {
                            let preview = r
                                .essence_preview
                                .as_deref()
                                .map(|p| format!("  {p}"))
                                .unwrap_or_default();
                            println!(
                                "{}  {}..{}  turns={} (real={})  essence={}{}",
                                r.thread_id,
                                mnemo_engine::date_of(r.first_ts),
                                mnemo_engine::date_of(r.last_ts),
                                r.turn_count,
                                r.real_turn_count,
                                r.essence_items,
                                preview
                            );
                        }
                    }
                }
            }
            Ok(())
        }
        ThreadCmd::Search {
            path,
            query,
            thread,
            top_k,
            max_bytes,
            context,
            format,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let mut req = mnemo_engine::ThreadSearchRequest::new(query)
                .top_k(top_k)
                .max_bytes(max_bytes)
                .context_turns(context);
            if let Some(t) = thread {
                req = req.thread(t);
            }
            let hits = db.thread_search(&req).map_err(fmt)?;
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".into())
                    );
                }
                OutputFormat::Jsonl => {
                    for h in &hits {
                        println!("{}", serde_json::to_string(h).unwrap_or_default());
                    }
                }
                OutputFormat::Table => {
                    if hits.is_empty() {
                        println!("no matching turns");
                    } else {
                        for h in &hits {
                            println!(
                                "score={:.3}  {}#{}  [{}]  {}  {}",
                                h.score,
                                h.thread_id,
                                h.turn_seq,
                                h.role,
                                mnemo_engine::date_of(h.created_at),
                                h.snippet
                            );
                            for ctx in &h.preceding_context {
                                println!("  context #{} [{}]: {}", ctx.seq, ctx.role, ctx.content);
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        ThreadCmd::Read {
            path,
            thread,
            from_seq,
            to_seq,
            max_bytes,
            format,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let res = db
                .thread_read(&thread, from_seq, to_seq, max_bytes)
                .map_err(fmt)?;
            match format {
                OutputFormat::Json => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&res).unwrap_or_else(|_| "{}".into())
                    );
                }
                OutputFormat::Jsonl => {
                    for t in &res.turns {
                        println!("{}", serde_json::to_string(t).unwrap_or_default());
                    }
                }
                OutputFormat::Table => {
                    if res.turns.is_empty() {
                        println!("no turns in range for thread '{}'", res.thread_id);
                    } else {
                        for t in &res.turns {
                            println!(
                                "#{} [{}] ({})  {}",
                                t.turn_seq,
                                t.role,
                                mnemo_engine::date_of(t.created_at),
                                t.content
                            );
                        }
                        if res.truncated {
                            if let Some(next) = res.next_seq {
                                println!(
                                    "[truncated: showed {}/{} turns within {max_bytes}B; rerun with --from-seq {next}]",
                                    res.returned_turns, res.total_turns_in_range
                                );
                            } else {
                                println!(
                                    "[truncated: showed {}/{} turns within {max_bytes}B]",
                                    res.returned_turns, res.total_turns_in_range
                                );
                            }
                        }
                    }
                }
            }
            Ok(())
        }
    }
}

/// Phase 12.7b: handle `mnemo essence {render|add|append|update|resolve|remove}`.
fn handle_essence_cmd(cmd: EssenceCmd) -> std::result::Result<(), String> {
    use mnemo_engine::{EssenceScope, EssenceSection};
    let parse_refs = |s: Option<String>| -> Option<Vec<String>> {
        s.map(|raw| {
            raw.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
        })
    };
    let resolve_scope =
        |thread: Option<String>, project: bool| -> std::result::Result<EssenceScope, String> {
            match (thread, project) {
                (Some(t), false) => Ok(EssenceScope::Thread(t)),
                (None, true) => Ok(EssenceScope::Project),
                (None, false) => {
                    Err("pass either --thread <id> or --project (clap also enforces this).".into())
                }
                (Some(_), true) => Err("--thread and --project are mutually exclusive.".into()),
            }
        };
    match cmd {
        EssenceCmd::Render {
            path,
            thread,
            project,
            budget,
            ids,
            all,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let scope = resolve_scope(thread, project)?;
            let mut db = open_r(&path, &pp).map_err(fmt)?;
            let out = db.essence_render(scope, budget, ids, all).map_err(fmt)?;
            print!("{out}");
            Ok(())
        }
        EssenceCmd::Add {
            path,
            section,
            text,
            thread,
            project,
            refs,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let section = EssenceSection::parse(&section).ok_or_else(|| {
                format!(
                    "unknown section '{section}' (want intent, conventions, decisions, state, open, next, lessons)"
                )
            })?;
            if section == EssenceSection::Timeline {
                return Err("use `mnemo essence append` for timeline entries".into());
            }
            let scope = resolve_scope(thread, project)?;
            let mut db = open_w(&path, &pp, "essence add").map_err(fmt)?;
            let id = db
                .essence_add(scope, section, &text, parse_refs(refs))
                .map_err(fmt)?;
            db.flush_noting()?;
            println!("{id}\tadded");
            Ok(())
        }
        EssenceCmd::Append {
            path,
            text,
            thread,
            project,
            refs,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let scope = resolve_scope(thread, project)?;
            let mut db = open_w(&path, &pp, "essence append").map_err(fmt)?;
            let id = db
                .essence_append_timeline(scope, &text, parse_refs(refs))
                .map_err(fmt)?;
            db.flush_noting()?;
            println!("{id}\tappended");
            Ok(())
        }
        EssenceCmd::Update {
            path,
            id,
            text,
            refs,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let id = id.unwrap_or_default();
            let ulid = parse_ulid(&id)?;
            let mut db = open_w(&path, &pp, "essence update").map_err(fmt)?;
            let outcome = db
                .essence_update(&ulid, &text, parse_refs(refs))
                .map_err(fmt)?;
            db.flush_noting()?;
            let s = match outcome {
                mnemo_engine::WriteOutcome::Updated => "updated",
                mnemo_engine::WriteOutcome::Unchanged => "unchanged",
                _ => "updated",
            };
            println!("{id}\t{s}");
            Ok(())
        }
        EssenceCmd::Resolve {
            path,
            id,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let id = id.unwrap_or_default();
            let ulid = parse_ulid(&id)?;
            let mut db = open_w(&path, &pp, "essence resolve").map_err(fmt)?;
            let outcome = db.essence_resolve(&ulid).map_err(fmt)?;
            db.flush_noting()?;
            let s = match outcome {
                mnemo_engine::WriteOutcome::Updated => "resolved",
                mnemo_engine::WriteOutcome::Unchanged => "already-resolved",
                _ => "resolved",
            };
            println!("{id}\t{s}");
            Ok(())
        }
        EssenceCmd::Remove {
            path,
            id,
            passphrase: pp,
        } => {
            let pp = secret_for(&path, &pp, &None)?;
            let id = id.unwrap_or_default();
            let ulid = parse_ulid(&id)?;
            let mut db = open_w(&path, &pp, "essence remove").map_err(fmt)?;
            db.essence_remove(&ulid).map_err(fmt)?;
            db.flush_noting()?;
            println!("{id}\tremoved");
            Ok(())
        }
    }
}

/// Self-contained end-to-end demonstration.
fn demo(path: &str) -> Result<()> {
    let _ = std::fs::remove_file(path);
    let pp = "demo-passphrase";
    let cfg = MnemoConfig {
        dimensions: 4,
        ..Default::default()
    };

    println!("creating encrypted database at {path} ...");
    let mut db = Mnemo::create(path, pp, cfg)?;

    let seeds = [
        (
            "user prefers concise answers",
            MemoryType::Semantic,
            [0.9, 0.1, 0.0, 0.1],
            0.9,
        ),
        (
            "user is based in Berlin",
            MemoryType::Semantic,
            [0.8, 0.2, 0.1, 0.0],
            0.7,
        ),
        (
            "ran the deploy script at 14:00",
            MemoryType::Episodic,
            [0.1, 0.9, 0.1, 0.0],
            0.4,
        ),
        (
            "to reset state, call clear() then reload",
            MemoryType::Procedural,
            [0.0, 0.1, 0.9, 0.2],
            0.6,
        ),
        (
            "scratch: temp calculation result",
            MemoryType::Working,
            [0.2, 0.2, 0.2, 0.9],
            0.2,
        ),
    ];
    for (content, mt, v, imp) in seeds {
        db.remember(
            Memory::new(content, mt, v.to_vec())
                .with_agent("assistant")
                .with_importance(imp),
        )?;
    }
    db.flush()?;
    println!("stored {} memories, flushed to disk\n", db.len());

    let info = db.build_index()?;
    db.flush()?;
    println!(
        "built ANN index: {} vectors, {} partitions, {} PQ subspaces",
        info.vectors, info.partitions, info.subspaces
    );

    println!("\nrecall for a query close to 'user preferences' (index-accelerated):");
    let req = RecallRequest::new(vec![0.85, 0.15, 0.05, 0.05]).top_k(3);
    for h in db.recall(&req)? {
        println!(
            "  score={:.3}  sim={:.3}  [{}]  {}",
            h.score,
            h.similarity,
            h.memory.memory_type.as_str(),
            h.memory.content
        );
    }

    println!("\nreopening to confirm persistence and encryption ...");
    // `close` consumes the handle and releases the file and its lock.
    db.close()?;
    let db = Mnemo::open(path, pp)?;
    println!("reopened: {} memories survive the round-trip", db.len());

    let raw = std::fs::read(path).unwrap_or_default();
    let needle = b"user prefers concise answers";
    let leaked = raw.windows(needle.len()).any(|w| w == needle);
    println!("plaintext 'user prefers concise answers' present in file bytes: {leaked}");

    println!("\ndemo complete.");
    Ok(())
}

/// EPIPE-1: the exit code when stdout's reader went away (`mnemo list |
/// head`): what a process killed by SIGPIPE reports on Unix.
#[cfg(unix)]
const EXIT_BROKEN_PIPE: i32 = 141;
#[cfg(not(unix))]
const EXIT_BROKEN_PIPE: i32 = 1;

/// EPIPE-1: Rust ignores SIGPIPE, so `println!` to a closed pipe panics
/// ("failed printing to stdout: Broken pipe"). That panic exits quietly
/// instead, as a SIGPIPE would; every other panic goes to the default hook.
fn quiet_broken_pipe() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        let pipe = msg.contains("Broken pipe")
            || msg.contains("os error 32)")
            || msg.contains("os error 232)")
            || msg.contains("pipe is being closed");
        if msg.starts_with("failed printing to stdout") && pipe {
            std::process::exit(EXIT_BROKEN_PIPE);
        }
        default(info);
    }));
}

/// v0.26.0 (`REV-030.1`): best-effort read-only check for working-tree edits or
/// commits landed since `since_ts` so `mnemo task update --status ready|done`
/// can emit its 1-line stderr consolidation advisory without ever failing.
fn git_has_changes_since(since_ts: i64) -> bool {
    let status_out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .output();
    if let Ok(out) = status_out {
        if out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
            return true;
        }
    }
    let log_out = std::process::Command::new("git")
        .args([
            "log",
            &format!("--since={since_ts}"),
            "--format=%H",
            "-n",
            "1",
        ])
        .output();
    if let Ok(out) = log_out {
        if out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
            return true;
        }
    }
    false
}

fn main() -> ExitCode {
    quiet_broken_pipe();
    // Windows' default main-thread stack is 1 MiB, and this CLI's
    // `run()` is a single ~600-line match whose debug-mode frame
    // reserves space for every variant's locals at once. Rust 1.95 +
    // the extra `embed_timeout` field on three subcommands pushed us
    // over the edge on `windows-latest` (stack overflow in every CLI
    // test, exit code 0xC00000FD). Running the dispatch on a worker
    // thread with 8 MiB of stack sidesteps the whole class — portable,
    // no linker flags, no cfg guards. The spawn + join overhead is
    // ~1 ms, invisible against disk I/O.
    const RUN_STACK: usize = 8 * 1024 * 1024;
    let handle = match std::thread::Builder::new()
        .name("mnemo-cli".into())
        .stack_size(RUN_STACK)
        .spawn(run)
    {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: could not start cli worker thread: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match handle.join() {
        Ok(r) => r,
        Err(_) => {
            eprintln!("error: cli worker thread panicked");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod cli_help_tests {
    use super::Cli;
    use clap::CommandFactory;

    const FORBIDDEN_HELP_TAGS: &[&str] = &[
        "Phase ",
        "REV-0",
        "RB-0",
        "13a",
        "12.2",
        "12.3 step",
        "12.4",
        "12.7",
        "decision.",
        "spec.v0",
        "(G7)",
        "MNemo",
        "Memory Nemo",
    ];

    fn assert_clean_help(label: &str, text: &str) {
        for pat in FORBIDDEN_HELP_TAGS {
            assert!(
                !text.contains(pat),
                "`{label} --help` leaked internal tag `{pat}`:\n{text}"
            );
        }
    }

    fn walk_subcommands(prefix: &str, cmd: &mut clap::Command, count: &mut usize) {
        let rendered = cmd.render_long_help().to_string();
        assert_clean_help(prefix, &rendered);
        *count += 1;
        let names: Vec<String> = cmd
            .get_subcommands()
            .filter(|s| s.get_name() != "help")
            .map(|s| s.get_name().to_string())
            .collect();
        for name in names {
            if let Some(sub) = cmd.find_subcommand_mut(&name) {
                let next = format!("{prefix} {name}");
                walk_subcommands(&next, sub, count);
            }
        }
    }

    #[test]
    fn help_leads_with_five_everyday_commands_and_leaks_zero_internal_tags() {
        // Run on an 8 MiB stack (matching `main()`) because debug builds of
        // `Cli::command()` reserve large stack frames for the 61-variant enum.
        std::thread::Builder::new()
            .name("cli-help-test".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let mut root = Cli::command();
                let top = root.render_long_help().to_string();

                // 5-command grouped layout with clean emnemo branding.
                assert!(top.starts_with("emnemo —"), "missing emnemo header:\n{top}");
                let start_here = top
                    .find("Start here (5 everyday commands):")
                    .expect("missing 5-command Start here header");
                let knowledge = top
                    .find("Knowledge & Provenance:")
                    .expect("missing Knowledge & Provenance section");
                let coord = top
                    .find("Multi-Agent Coordination:")
                    .expect("missing Multi-Agent Coordination section");
                let storage = top
                    .find("Storage, Sync & Crypto:")
                    .expect("missing Storage, Sync & Crypto section");
                assert!(start_here < knowledge && knowledge < coord && coord < storage);

                let start_block = &top[start_here..knowledge];
                for everyday in ["onboard", "recall", "remember", "why", "inspect"] {
                    assert!(
                        start_block.contains(&format!("  {everyday} ")),
                        "Start here block missing `{everyday}`:\n{start_block}"
                    );
                }

                // Every registered clap subcommand must appear in top-level `--help`.
                for sub in root.get_subcommands() {
                    let name = sub.get_name();
                    assert!(
                        top.contains(&format!("  {name} ")),
                        "top-level --help missing subcommand `{name}`"
                    );
                }

                // Recursively verify ZERO internal tag leaks across top-level + ALL subcommands
                // (including remember, recall, essence render, task, confirm, commit, doctor,
                // boot, onboard).
                let mut audited = 0;
                walk_subcommands("mnemo", &mut root, &mut audited);
                assert!(
                    audited >= 60,
                    "expected >= 60 audited help surfaces, got {audited}"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
