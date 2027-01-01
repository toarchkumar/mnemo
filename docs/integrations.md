# Agent Framework & Runtime Integrations

emnemo ships **zero-bloat, zero-mandatory-dependency** official integrations for
agent runtimes (**OpenClaw**, **Hermes Agent**, **T3 Code**) and TypeScript/Node.js
and Python agent frameworks — all backed by the same encrypted, single-file
`.mnemo` brain (AES-256-GCM + Argon2id, local hybrid semantic/BM25 recall, and
v0.26.0 Decision Provenance).

| # | Integration | Install / Entry Point |
|---|---|---|
| 1 | **Vercel AI SDK v5 / v6** | `npm install mnemo-engine` → `mnemo-engine/vercel-ai` |
| 2 | **LangGraph.js** | `npm install mnemo-engine` → `mnemo-engine/langgraph` |
| 3 | **OpenAI Agents JS & Mastra** | `npm install mnemo-engine` → `mnemo-engine/agents` |
| 4 | **LangGraph Python** | `pip install mnemo-engine` → `mnemo_engine.integrations.langgraph` |
| 5 | **PydanticAI, OpenAI Agents Python & CrewAI** | `pip install mnemo-engine` → `mnemo_engine.integrations.tools` |
| 6 | **Claude Agent SDK & MCP Clients** | `mnemo serve --mcp` |
| 7 | **T3 Code** | `mnemo onboard --client t3code` |
| 8 | **OpenClaw** | `openclaw plugins install npm:mnemo-engine` (`plugins.slots.memory = "emnemo"`) |
| 9 | **Hermes Agent** | `pip install mnemo-engine` (`memory.provider: emnemo`) |
| 10 | **Obsidian & GitHub Wiki Mirror** | `mnemo render --wiki <dir>` |
| 11 | **Dedicated Local Brain Folders & Cloud Workspaces** | `mnemo onboard --brain <path>` |
| 12 | **GitHub PR Decision Brief Action** | `toarchkumar/mnemo/actions/pr-brief` (`mnemo brief --from-export`) |

- **Zero mandatory framework runtime dependencies**:
  - npm `mnemo-engine` has **zero** `dependencies` (all framework
    `peerDependencies` are marked optional) and **zero Zod** requirement.
  - PyPI `mnemo-engine` has **zero** runtime `dependencies` — all integrations
    use lazy / duck-typed interfaces and ship inside the wheel under
    `mnemo_engine.integrations.*`.
- **Strict namespace segment-boundary isolation**:
  - Both TypeScript and Python `MnemoStore` adapters encode namespaces with
    unambiguous segment escaping (`lg:<seg0>/<seg1>::<key>`) and match prefixes
    strictly by segment boundary, so `["user_1"]` **never** matches `["user_10"]`.
- **Privacy & epistemic parity**:
  - `why` and `brief` enforce `VisibilitySet::DEFAULT` (excluding `private`
    records and raw turns) and redact secrets and OS home paths across every
    surface.

---

## 1. Vercel AI SDK v5 / v6 (`mnemo-engine/vercel-ai`)

Works with both **AI SDK v5** (`specificationVersion: 'v2'`) and **AI SDK v6**
(`specificationVersion: 'v3'`). Uses standard JSON Schema `inputSchema` (no Zod
required; optionally pass `jsonSchema` from `'ai'` via `schemaFactory`).

```ts
import { generateText, jsonSchema, wrapLanguageModel } from 'ai';
import { openai } from '@ai-sdk/openai';
import { Mnemo } from 'mnemo-engine';
import { mnemoTools, mnemoMiddleware } from 'mnemo-engine/vercel-ai';

await using db = await Mnemo.open('./project.mnemo', process.env.MNEMO_PASSPHRASE!);
await db.useBuiltinEmbedder();

// Automatic budgeted recall injection (framed as data, not instructions)
// + encrypted LLM response caching via db.cacheGet / db.cachePut.
const model = wrapLanguageModel({
  model: openai('gpt-4o-mini'),
  middleware: mnemoMiddleware(db, {
    specificationVersion: 'v3', // 'v2' for AI SDK v5, 'v3' for AI SDK v6
    topK: 5,
    maxBytes: 2048,
    cacheNamespace: 'vercel-ai',
    cacheTtlSecs: 3600,
  }),
});

// Exposes recall, remember, why, brief, and confirm with JSON Schema inputSchema.
const tools = mnemoTools(db, { schemaFactory: jsonSchema });

const { text } = await generateText({
  model,
  tools,
  prompt: 'Why did we pick exponential backoff for Stripe webhooks?',
});
```

---

## 2. LangGraph.js (`mnemo-engine/langgraph`)

Implements LangGraph.js `BaseStore` (`get`, `put`, `delete`, `search`,
`listNamespaces`, `batch`) over deterministic keyed records in `.mnemo` with
strict namespace segment-boundary isolation (`['user_1']` never matches
`['user_10']`).

```ts
import { Mnemo } from 'mnemo-engine';
import { MnemoStore } from 'mnemo-engine/langgraph';

await using db = await Mnemo.open('./agent.mnemo', process.env.MNEMO_PASSPHRASE!);
await db.useBuiltinEmbedder();

const store = new MnemoStore(db);

await store.put(['user_1', 'preferences'], 'editor', {
  theme: 'dark',
  tabSize: 2,
});

// Exact lookup
const item = await store.get(['user_1', 'preferences'], 'editor');

// Semantic + metadata-filtered search strictly within ['user_1']
// (guaranteed never to return items under ['user_10'])
const hits = await store.search(['user_1'], {
  query: 'editor theme preference',
  filter: { theme: 'dark' },
  limit: 5,
});

// List namespaces + batch operations
const namespaces = await store.listNamespaces({ prefix: ['user_1'], maxDepth: 2 });
await store.batch([
  { namespace: ['user_1', 'notes'], key: 'n1', value: { text: 'Prefers Rust' } },
  { namespace: ['user_1', 'notes'], key: 'n1' },
]);
```

---

## 3. OpenAI Agents SDK & Mastra (`mnemo-engine/agents`)

Canonical zero-dependency tool definitions (`mnemoToolDefinitions`) plus thin
converters for `@openai/agents` (`FunctionTool`) and Mastra (`@mastra/core`).

```ts
import { Mnemo } from 'mnemo-engine';
import {
  mnemoToolDefinitions,
  toOpenAIAgentsTools,
  toMastraTools,
} from 'mnemo-engine/agents';

await using db = await Mnemo.open('./project.mnemo', process.env.MNEMO_PASSPHRASE!);
await db.useBuiltinEmbedder();

// OpenAI Agents SDK (@openai/agents):
// Returns FunctionTool[] ({ type: 'function', name, description, parameters, strict: false, invoke })
const openAiTools = toOpenAIAgentsTools(db);

// Mastra (@mastra/core):
// Returns { recall, remember, why, brief, confirm } with { id, description, inputSchema, execute }
const mastraTools = toMastraTools(db);

// Custom framework / raw JSON Schema definitions:
const rawDefinitions = mnemoToolDefinitions(db);
```

---

## 4. Python LangGraph (`mnemo_engine.integrations.langgraph`)

Full synchronous and asynchronous LangGraph `BaseStore` (`get`/`aget`,
`put`/`aput`, `delete`/`adelete`, `search`/`asearch`,
`list_namespaces`/`alist_namespaces`, `batch`/`abatch`) with identical strict
namespace segment-boundary isolation (`("user_1",)` never matches `("user_10",)`).

```python
import mnemo_engine
from mnemo_engine.integrations.langgraph import MnemoStore

with mnemo_engine.open("agent.mnemo", passphrase="...", dimensions=384) as db:
    store = MnemoStore(db)

    store.put(("user_1", "preferences"), "editor", {"theme": "dark"})
    item = store.get(("user_1", "preferences"), "editor")

    # Strict prefix isolation: ("user_1",) never matches ("user_10",)
    hits = store.search(("user_1",), query="dark theme", limit=5)
    namespaces = store.list_namespaces(prefix=("user_1",), max_depth=2)

    # Async methods run off the event loop via asyncio.to_thread:
    # item = await store.aget(("user_1", "preferences"), "editor")
    # hits = await store.asearch(("user_1",), query="dark theme")
```

---

## 5. Python PydanticAI, OpenAI Agents Python SDK & CrewAI (`mnemo_engine.integrations.tools`)

`mnemo_tools(db)` returns 5 strictly-typed Python callables with explicit type
annotations and docstrings (`mnemo_recall`, `mnemo_remember`, `mnemo_why`,
`mnemo_brief`, `mnemo_confirm`) — zero framework imports required.
`MnemoCache` provides encrypted exact-key and semantic result caching (plus a
`@cache.cached()` decorator).

```python
import mnemo_engine
from mnemo_engine.integrations.tools import MnemoCache, mnemo_tools

with mnemo_engine.open("project.mnemo", passphrase="...", dimensions=384) as db:
    tools = mnemo_tools(db)

    # PydanticAI:
    # from pydantic_ai import Agent
    # agent = Agent("openai:gpt-4o-mini", tools=tools)

    # OpenAI Agents Python SDK:
    # from agents import Agent, function_tool
    # agent = Agent(name="assistant", tools=[function_tool(fn) for fn in tools])

    # CrewAI:
    # Pass any callable in `tools` wrapped with `@tool` or directly into your task.

    # Encrypted LLM / tool result caching:
    cache = MnemoCache(db, namespace="llm", ttl_secs=3600)

    @cache.cached()
    def summarize_diff(commit_sha: str) -> dict:
        return {"sha": commit_sha, "summary": "..."}
```

---

## 6. Claude Agent SDK (Native MCP — Zero Adapter Code Needed)

Claude Agent SDK consumes MCP servers natively. Because emnemo ships a built-in
stdio MCP server (`mnemo serve --mcp`) exposing `recall`, `remember`, `why`,
`brief`, `confirm`, `essence`, `task`, and `finding`, **no adapter library is
needed**:

```ts
// TypeScript Claude Agent SDK
import { query } from '@anthropic-ai/claude-agent-sdk';

for await (const msg of query({
  prompt: 'Check why we chose Argon2id for key wrapping, then summarize open tasks.',
  options: {
    mcpServers: {
      mnemo: {
        command: 'mnemo',
        args: ['serve', '--mcp'],
      },
    },
  },
})) {
  console.log(msg);
}
```

```python
# Python Claude Agent SDK
from claude_agent_sdk import ClaudeAgentOptions, query

options = ClaudeAgentOptions(
    mcp_servers={
        "mnemo": {
            "command": "mnemo",
            "args": ["serve", "--mcp"],
        }
    }
)
```

In a git repository onboarded with `mnemo onboard`, `mnemo serve --mcp` opens
`.git/mnemo/project.mnemo` automatically using the OS keychain — no plaintext
passphrase in config files.

---

## 7. T3 Code (Cross-Worktree Shared Brain)

[T3 Code](https://t3.codes) runs parallel Claude Code, Codex, and Antigravity
threads in isolated per-branch Git worktrees. With **emnemo**, every worktree
and provider automatically shares the same encrypted project brain — zero API
keys, zero file copies, and zero cloud sync.

### One-command setup

Inside your repository:

```bash
mnemo init && mnemo onboard --client t3code
```

Aliases `t3` and `t3-code` are accepted too (`mnemo onboard --client t3`).
If `${T3CODE_HOME:-~/.t3}/userdata` already exists, a plain `mnemo onboard`
detects T3 Code automatically.

### Manual `${T3CODE_HOME:-~/.t3}/userdata/settings.json` snippet

If you prefer to wire it by hand (or import via **T3 Settings -> Tools**), add
`mcpServers.mnemo` using strictly **pathless** arguments — never pass `-C` or a
repo-specific `.mnemo` path into T3 Code's environment-wide `settings.json`:

```json
{
  "mcpServers": {
    "mnemo": {
      "enabled": true,
      "transport": {
        "type": "stdio",
        "command": "/path/to/mnemo",
        "args": ["serve", "--mcp", "--shared"],
        "env": []
      }
    }
  }
}
```

Replace `/path/to/mnemo` with the absolute path from `which mnemo`, because GUI
launches may not inherit `~/.local/bin` on `PATH`. T3 Code hot-reloads `settings.json` on save,
and `mnemo onboard --client t3code --undo` removes only `mcpServers.mnemo`
without touching the rest of your settings.

### Why it works across every T3 Code worktree

`mnemo` resolves the project brain through `<git-common-dir>/mnemo/project.mnemo`
(`git rev-parse --git-common-dir --path-format=absolute` when checking manually;
`mnemo` itself already joins and canonicalizes relative `.git` paths, so Main
and every linked worktree share one brain while separate clones get their own)
and MCP `roots/list`. Because every linked Git worktree shares one common `.git`
directory, Worktree A (e.g. Claude Code) and Worktree B (e.g. Codex or
Antigravity) open the exact same encrypted brain and share confirmed decisions,
`mnemo why` lineage, pinned invariants, and task/claim coordination
automatically. When you open a repo without a project brain, pathless
`mnemo serve --mcp --shared` starts unbound cleanly without touching another
repo's brain.

### Two T3 Code caveats to keep in mind

1. **Avoid duplicate `mnemo` server registration:** T3 Code injects
   `mcpServers` from `~/.t3/userdata/settings.json` on top of whatever MCP
   servers an underlying CLI loads from its own config (e.g. Claude Code's
   `~/.claude.json` / `.mcp.json` or Codex's `.codex/config.toml`). If both
   define a server named `mnemo`, open **T3 Settings -> Tools** and check each
   entry's source/args before toggling one off:
   - **T3-level entry (`~/.t3/userdata/settings.json`):** strictly pathless
     (`["serve", "--mcp", "--shared"]`, no `-C` or repo path) — keep this
     enabled so every worktree and every separate clone binds automatically via
     MCP `roots/list`.
   - **Agent-level CLI entry (`~/.claude.json`, `.mcp.json`, or
     `.codex/config.toml`):** repo-scoped (often with `-C <repo>` or a repo
     `.mcp.json`) — toggle off or remove the duplicate here when driving the
     repo through T3 so separate clones keep their working T3 registration.
2. **Lifecycle hooks in fresh worktrees:** T3 Code creates fresh linked Git
   worktrees that inherit committed files, not untracked local-scope hook
   configs (such as `.claude/settings.local.json` or untracked
   `.agents/plugins/mnemo/`). If you also want automatic `SessionStart` /
   `PreToolUse` / transcript-capture hooks inside every new T3 worktree, either
   commit project-scoped hooks (`mnemo onboard --scope project`) or add a
   one-line `runOnWorktreeCreate` script in your repo's `t3.json` (for example,
   `mnemo onboard --yes --client claude-code`).

---

## 8. OpenClaw (`openclaw plugins install npm:mnemo-engine`)

Drop **emnemo** (powered by `mnemo-engine`) directly into OpenClaw's `memory`
plugin slot with **zero cloud API keys**, **zero external vector database**,
and **one AES-256-GCM encrypted `.mnemo` file** (`openclaw.plugin.json` +
`mnemo-engine/openclaw` ship inside the `mnemo-engine` npm package).

### Install & verify

```sh
openclaw plugins install npm:mnemo-engine
openclaw plugins inspect emnemo --runtime --json
```

### Minimal `openclaw.json`

Activate `emnemo` in `plugins.slots.memory` (all `plugins.entries.emnemo.config`
fields are optional):

```json
{
  "plugins": {
    "slots": {
      "memory": "emnemo"
    },
    "entries": {
      "emnemo": {
        "enabled": true,
        "config": {
          "dbPath": "~/.openclaw/memory/emnemo.mnemo",
          "passphraseEnv": "MNEMO_PASSPHRASE",
          "autoRecall": true,
          "autoCapture": true,
          "maxRecallBytes": 4000,
          "topK": 5,
          "minScore": 0.2
        }
      }
    }
  }
}
```

### Key & headless ergonomics

Never put a plaintext passphrase in `openclaw.json`. The plugin resolves the
brain secret in order:

1. `process.env[config.passphraseEnv]` (default `MNEMO_PASSPHRASE`) or
   `MNEMO_KEY` (32 raw bytes or 64 hex characters).
2. OS Keychain (`Mnemo.openWithKeychain` when opening an existing brain).
3. Headless fallback: atomically creates a `0o600` 32-byte keyfile at
   `<dirname(dbPath)>/emnemo.key` (default `~/.openclaw/memory/emnemo.key`) using `O_CREAT | O_EXCL`
   and refuses to create or read a fallback keyfile inside a `.git` checkout
   unless `allowGitKeyfile: true` is explicitly configured.

### Security, runtime isolation & live inspection

- **Tools & hooks:** registers `memory_recall`, `memory_store`, `memory_forget`,
  and `memory_why`, plus `before_prompt_build` (bounded `<emnemo-memories>`
  recall framed strictly as untrusted historical data) and `agent_end`
  (encrypted thread archiving + bounded deterministic rule/decision capture as
  `[Hypothesis]`). Secrets are redacted before storage and prompt-injection
  patterns are refused.
- **`providerRuntime` authority isolation:** enforces OpenClaw's read authority
  boundary (`operator` allowed, `owner-private` strictly scoped to its own
  `agentId` with cross-agent reads denied, and `host` authority denied on
  private agent memory).
- **Incognito sessions:** when OpenClaw marks a session/context as incognito,
  both `before_prompt_build` auto-recall and `agent_end` archiving/auto-capture
  skip cleanly with zero brain writes.
- **Shared-mode live inspection:** the plugin opens the brain in shared mode
  (`Mnemo.openShared`), so you can inspect or mirror the live brain alongside a
  running OpenClaw gateway without stopping it:

```sh
# With MNEMO_PASSPHRASE / OS keychain:
mnemo inspect ~/.openclaw/memory/emnemo.mnemo
mnemo render --wiki docs/openclaw-memory ~/.openclaw/memory/emnemo.mnemo

# Or with the headless 0600 fallback keyfile:
mnemo inspect --key-file ~/.openclaw/memory/emnemo.key ~/.openclaw/memory/emnemo.mnemo
mnemo render --key-file ~/.openclaw/memory/emnemo.key --wiki docs/openclaw-memory ~/.openclaw/memory/emnemo.mnemo
```

---

## 9. Hermes Agent (`pip install mnemo-engine`)

Drop **emnemo** (powered by `mnemo-engine`) into Hermes Agent as a native
`MemoryProvider` with **zero cloud API keys**, **zero external server**, and
**automatic entry-point discovery** (`hermes_agent.memory_providers`).

### Zero-copy setup (`in_process` mode)

```sh
pip install mnemo-engine
```

Then enable `emnemo` in `~/.hermes/config.yaml`:

```yaml
memory:
  provider: emnemo
```

Hermes Agent discovers `emnemo` automatically via the
`hermes_agent.memory_providers` entry point (`emnemo = "mnemo_engine.integrations.hermes"`).
By default, it stores one AES-256-GCM encrypted `.mnemo` brain (and an optional
`0o600` `.key` fallback when `MNEMO_PASSPHRASE`, `MNEMO_KEY`, and OS keychain
are unavailable) under `$HERMES_HOME/emnemo/memory.mnemo`. Optionally run
`hermes memory setup` to write profile-scoped settings to
`$HERMES_HOME/emnemo/config.json` (`db_path`, `passphrase_env`,
`max_recall_bytes`, `top_k`, `min_score`, `allow_git_keyfile`), or provide
`MNEMO_HERMES_DB` via your Hermes profile's secret scope to point at a custom
path — in which case the brain and any optional `0o600` keyfile live at/beside
that configured path (still refusing git checkouts by default unless
`allow_git_keyfile: true`).

### Key & headless ergonomics

Profile-scoped overrides (`MNEMO_PASSPHRASE` / `passphrase_env`, `MNEMO_KEY`,
`MNEMO_HERMES_DB`) are read strictly via Hermes's `agent.secret_scope.get_secret(...)`
(zero direct `.env` file reads and never falling back to process-wide
`os.environ` inside Hermes; standalone mode outside Hermes reads `os.environ`):

1. `MNEMO_PASSPHRASE` (or the env var named by `passphrase_env`) / `MNEMO_KEY`.
2. OS Keychain (when opening an existing brain).
3. Headless fallback: atomically creates a `0o600` 32-byte keyfile at
   `$HERMES_HOME/emnemo/.key` by default, or `<db_path parent>/.key` when a
   custom `db_path` / `MNEMO_HERMES_DB` is configured (`O_CREAT | O_EXCL`,
   refusing `.git` checkouts unless `allow_git_keyfile: true`).

### Host-isolation mode (`plugins.isolation: host`)

When running Hermes Agent with `plugins.isolation: host`, copy the 11-line
shim from [`integrations/hermes/__init__.py`](../integrations/hermes/__init__.py)
into your profile's plugin directory:

```sh
mkdir -p "${HERMES_HOME:-$HOME/.hermes}/plugins/emnemo"
cp integrations/hermes/__init__.py "${HERMES_HOME:-$HOME/.hermes}/plugins/emnemo/__init__.py"
```

### Multi-profile isolation, safety & live inspection

- **Tools & lifecycle:** exposes `emnemo_recall`, `emnemo_remember`,
  `emnemo_why`, and `emnemo_forget` as raw OpenAI function schemas, plus
  `prefetch` / `queue_prefetch` (strictly framed `<emnemo-memories>` data
  within `max_recall_bytes`), `sync_turn` (**whole conversations — every user
  and assistant turn — are stored encrypted in the `.mnemo` brain by default**
  for primary sessions, skipping non-primary contexts `subagent`/`cron`/`flush`
  and redacting secrets before storage, plus bounded deterministic `[Hypothesis]`
  capture with prompt-injection filtering), `on_pre_compress`,
  `on_session_end`, and `shutdown`.
- **Profile multiplexing:** zero module/class-level mutable state — every
  `register(ctx)` constructs a fresh `MnemoMemoryProvider` guarded by its own
  `threading.RLock` and bound strictly to the `hermes_home` passed to
  `initialize(session_id, ...)`, so one Hermes gateway safely multiplexes
  multiple profiles concurrently without cross-profile bleed.
- **Non-primary write suppression:** subagents and cron/delegated runs with
  `agent_context != "primary"` can recall normally, while `sync_turn`,
  `emnemo_remember`, and `emnemo_forget` suppress writes so delegated runs
  cannot pollute the primary profile brain.
- **Live inspection alongside Hermes:** opened with `shared=True`, so you can
  browse or export a live Obsidian/GitHub wiki mirror while Hermes is running:

```sh
# With MNEMO_PASSPHRASE / OS keychain:
mnemo inspect "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"
mnemo render --wiki docs/hermes-memory "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"

# Or with the headless profile keyfile:
mnemo inspect --key-file "${HERMES_HOME:-$HOME/.hermes}/emnemo/.key" \
  "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"
```

---

## 10. Obsidian & GitHub Markdown Wiki Mirror (`mnemo render --wiki`)

Project any `.mnemo` brain deterministically into 5 interlinked Markdown files
that open natively in both **Obsidian** (Graph View + backlinks) and
**GitHub/GitLab/VS Code** (standard relative `[links](./file.md)`, never bare
`[[wikilinks]]`, and timestamp-free YAML frontmatter for 0-line `git diff`s):

```sh
mnemo render --wiki docs/memory
```

Writes only the 5 owned files (`index.md`, `decisions.md`, `dead-ends.md`,
`invariants.md`, `hypotheses.md`), skips rewriting unchanged files so Obsidian
file watchers stay quiet, never touches sibling human notes or `.obsidian/`,
and omits `private` records and unverified `SECURITY` findings. Programmatic
projection is also available via `db.render_wiki()` (Python) and
`await db.renderWiki()` (Node.js).

---

## 11. Dedicated Local Brain Folders & Cloud-Synced Workspaces

Keep workspace documents inside iCloud Drive, Dropbox, OneDrive, Google Drive,
or macOS `~/Desktop` / `~/Documents` while keeping the encrypted `.mnemo`
database and its `flock` sidecar strictly on local disk — with zero pointer
files written inside the workspace:

- **Dedicated brain path (Git or non-git):**
  ```sh
  mnemo onboard --brain ~/Brains/finance.mnemo --yes
  ```
  Creates or adopts `~/Brains/finance.mnemo` (arbitrary filename/location, never
  changing permissions on an existing shared parent like `~/Brains`) and binds
  `workspace_root -> brain_path` in the machine-local registry
  `~/.mnemo/workspaces.json` (`0600` inside `0700` `~/.mnemo/`). Zero-arg CLI,
  hooks, MCP `roots/list`, and `mnemo inspect ~/Brains/finance.mnemo` all
  resolve the bound brain and workspace root automatically.
- **Automatic safe default for cloud-synced folders:** running `mnemo onboard`
  on a fresh workspace under `~/Library/Mobile Documents`,
  `~/Library/CloudStorage`, or macOS `~/Desktop` / `~/Documents` (without
  `*.nosync`) automatically places the brain on local disk under
  `~/.mnemo/brains/<slug>-<hash>.mnemo` (overridable via `$MNEMO_BRAIN_DIR` or
  `default_brain_dir` in `~/.mnemo/workspaces.json`) and binds it with a one-line
  notice.
- **`.mnemo.nosync` parity:** macOS users who prefer keeping a non-git brain
  inside the workspace folder can use `<workspace>/.mnemo.nosync/project.mnemo`
  alongside `.mnemo/project.mnemo` across CLI, hooks, MCP, and `inspect`.
- **Relocate or manage bindings anytime:**
  ```sh
  mnemo brain move ~/Brains/finance.mnemo   # checks locks, moves file, cleans old sidecar, updates registry
  mnemo workspaces list                     # inspect bindings ([ok], [stale], [conflict])
  mnemo workspaces prune                    # remove stale entries (never deletes .mnemo files)
  mnemo workspaces unbind                   # remove current workspace binding (never deletes .mnemo files)
  ```
  OS Keychain entries are keyed by the brain's internal salt (not path), so
  moved brains unlock automatically with zero key re-entry. `mnemo doctor` also
  checks `~/.mnemo/workspaces.json` for stale or conflicting bindings.

---

## 12. GitHub PR Decision Brief Action (`actions/pr-brief`)

Post a **sticky, read-only Decision Brief comment** on every pull request from
your committed `docs/brain.md` (`mnemo export --git`) or `docs/memory/`
(`mnemo render --wiki`) — with **zero passphrase, zero secrets, and zero
embedder downloads** in CI:

```yaml
name: Decision Brief
on:
  pull_request:
    types: [opened, synchronize, reopened]

permissions:
  contents: read
  pull-requests: write

jobs:
  pr-brief:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: toarchkumar/mnemo/actions/pr-brief@v0.34.0
        with:
          # Optional: auto-detects docs/brain.md, else docs/memory
          source: docs/brain.md
          budget: 6144
          post-if-empty: "false"
```

### How it works & security guarantees

- **Zero-passphrase read-only projection:** runs
  `mnemo brief --from-export <source> --changed-files -` directly over your
  committed export or wiki directory (never opens a `.mnemo` file or asks for a
  keychain/passphrase). You can also run it locally against any git range:
  ```sh
  mnemo brief --from-export docs/brain.md --diff origin/main...HEAD --pr
  ```
- **Dedicated `## Dead Ends Avoided` section:** live `dead_end.*` and `lesson.*`
  records render right after `## Confirmed Decisions` so PR reviewers immediately
  see traps already ruled out for the touched files or parent directories, with
  uncovered `[Unknown]` files capped cleanly at 15 lines.
- **Strict `SHA256SUMS` verification:** downloads the platform CLI binary from
  GitHub Releases and verifies its SHA-256 checksum against the release
  `SHA256SUMS` file (never unverified `curl | sh`). Air-gapped runners can pass
  `mnemo-path` to use a pre-installed binary.
- **Fork-PR safe & idempotent:** updates a single sticky comment marked
  `<!-- emnemo-pr-brief -->` (skipping silently when zero records match unless
  `post-if-empty: "true"`). On read-only fork PR tokens (`HTTP 401/403`), writes
  the brief to `$GITHUB_STEP_SUMMARY` with a notice instead of failing CI red.
- **Zero shell expression injection:** no `${{ github.event.* }}` values are ever
  interpolated into shell commands; PR metadata is read from `GITHUB_EVENT_PATH`.
