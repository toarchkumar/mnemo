# Agent Framework Integrations

emnemo ships **zero-bloat, zero-mandatory-dependency** official integrations for
TypeScript/Node.js and Python agent frameworks — all backed by the same
encrypted, single-file `.mnemo` brain (AES-256-GCM + Argon2id, local hybrid
semantic/BM25 recall, and v0.26.0 Decision Provenance).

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
(`git rev-parse --git-common-dir`) and MCP `roots/list`. Because every linked
Git worktree shares one common `.git` directory, Worktree A (e.g. Claude Code)
and Worktree B (e.g. Codex or Antigravity) open the exact same encrypted brain
and share confirmed decisions, `mnemo why` lineage, pinned invariants, and
task/claim coordination automatically. When you open a repo without a project
brain, pathless `mnemo serve --mcp --shared` starts unbound cleanly without
touching another repo's brain.

### Two T3 Code caveats to keep in mind

1. **Avoid duplicate `mnemo` server registration:** T3 Code injects
   `mcpServers` from `settings.json` on top of whatever MCP servers an
   underlying CLI loads from its own config (e.g. Claude Code's `.mcp.json` /
   `~/.claude.json` or Codex's `.codex/config.toml`). If both define a server
   named `mnemo`, open **T3 Settings -> Tools** and toggle off the duplicate
   entry (or keep `mnemo` in T3 Code only for repos you drive exclusively
   through T3).
2. **Lifecycle hooks in fresh worktrees:** T3 Code creates fresh linked Git
   worktrees that inherit committed files, not untracked local-scope hook
   configs (such as `.claude/settings.local.json` or untracked
   `.agents/plugins/mnemo/`). If you also want automatic `SessionStart` /
   `PreToolUse` / transcript-capture hooks inside every new T3 worktree, either
   commit project-scoped hooks (`mnemo onboard --scope project`) or add a
   one-line `runOnWorktreeCreate` script in your repo's `t3.json` (for example,
   `mnemo onboard --yes --client claude-code`).

---

## 8. Obsidian & GitHub Markdown Wiki Mirror (`mnemo render --wiki`)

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
