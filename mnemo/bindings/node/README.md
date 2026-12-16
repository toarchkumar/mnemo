# emnemo — Node.js & TypeScript Bindings (`mnemo-engine`)

Encrypted, single-file agent memory & decision provenance for **Node.js (>= 20 LTS)**, **TypeScript**, **Bun**, and **Deno** — **emnemo** powered by the `mnemo-engine` Rust core via **NAPI-RS v3** (N-API >= 8).

One `.mnemo` file holds vectors, text, structured metadata, the write-ahead log, the IVF+PQ index, encrypted result cache, threads, essence, and snapshot history — with **zero background servers**, **zero Tokio runtime bloat**, and **zero mandatory framework dependencies**.

- Repository: [github.com/toarchkumar/mnemo](https://github.com/toarchkumar/mnemo)
- Homepage: [emnemo.com](https://emnemo.com/)
- Framework recipes: [`docs/integrations.md`](https://github.com/toarchkumar/mnemo/blob/main/docs/integrations.md)

## Install

```bash
npm install mnemo-engine
```

Prebuilt native binaries are installed automatically via platform `optionalDependencies` (`@emnemo/mnemo-engine-<target>`):

| Platform | Architecture | Native subpackage |
|---|---|---|
| macOS | Apple Silicon (`arm64`) | `@emnemo/mnemo-engine-darwin-arm64` |
| macOS | Intel (`x64`) | `@emnemo/mnemo-engine-darwin-x64` |
| Linux (glibc `<= 2.35`) | `x64` | `@emnemo/mnemo-engine-linux-x64-gnu` |
| Linux (glibc `<= 2.35`) | `arm64` | `@emnemo/mnemo-engine-linux-arm64-gnu` |
| Windows (MSVC) | `x64` | `@emnemo/mnemo-engine-win32-x64-msvc` |

Supports dual **ESM (`import`)** and **CommonJS (`require`)** with strict bundled `.d.ts` / `.d.mts` declarations and zero dual-package hazard.

## Quickstart (ESM & TypeScript)

```ts
import { Mnemo } from 'mnemo-engine';

const db = await Mnemo.create('agent.mnemo', process.env.MNEMO_PASSPHRASE!, {
  dimensions: 384,
});

try {
  // Use the built-in local Candle embedder (384-dim, downloaded once with SHA-256 verification)
  // or register your own async JS callback with db.setEmbedder(fn, { name, dimensions }).
  await db.useBuiltinEmbedder();

  await db.rememberKeyed(
    'decision.wal-fsync',
    'Keep WAL commits single-fsync for crash durability.',
    { confirm: true, refs: ['file:src/wal.rs'], confirmedBy: 'alice' }
  );
  await db.flush();

  const hits = await db.recallText('WAL crash durability', {
    topK: 5,
    confirmedOnly: true,
  });
  console.log(hits[0]?.content);
} finally {
  await db.close();
}
```

Handles also implement `Symbol.asyncDispose` and `Symbol.dispose` (`await using db = await Mnemo.open(...)`).

## Async-First API Overview

All heavy and I/O operations run asynchronously on libuv's thread pool via NAPI-RS v3 `AsyncTask` (never blocking the Node.js event loop, with zero Tokio runtime dependency):

- **Lifecycle:** `Mnemo.create`, `Mnemo.open` (with passphrase or `{ key }`), `Mnemo.openWithKeychain`, `Mnemo.openShared`, `db.flush()`, `db.close()`, `db.compact()`, `db.verify()`, `generateKey()`, `buildInfo()`.
- **Memory & Hybrid Recall:** `db.remember` (accepts zero-copy `Float32Array | number[]`), `db.rememberText`, `db.rememberKeyed` (supporting `pinned`/`pinScope`, `refs`, `epistemic`, `confirm`), `db.update`, `db.get`, `db.delete` / `db.forget`, `db.history`, `db.memories`, `db.recall`, `db.recallText`, `db.recallTextBudgeted`.
- **Hardened State & Privacy (v0.28):** `db.commitDeltas(batch)` (atomic multi-key provenance commits with `eventId` strict replay idempotency, `commitMessage`, and `dryRun`), `db.pinned(opts?)` (zero-omission deterministic read throwing `InvalidArgumentError` on overflow unless `unlimited: true`), and `db.policy()` (strictly read-only inside-brain privacy policy inspection).
- **Snapshots & PITR:** `db.snapshots()`, `db.restore(txnId)`, `db.restoreTo(unixSecs)`.
- **Threads, Essence & Result Cache:** `db.threadAppend`, `db.threadList`, `db.threadSearch` (v0.29: optional `contextTurns` `0..=3` returning sanitized `<= 200 B` `precedingContext` snippets inside `maxBytes`), `db.threadRead`, `db.essenceAdd`, `db.essenceUpdate`, `db.essenceResolve`, `db.essenceRender`, `db.cachePut`, `db.cacheGet`, `db.cachePutSemantic`, `db.cacheGetSemantic`.
- **Sync Escape Hatches:** `Mnemo.openSync`, `db.getSync`, `db.recallSync`, `db.cacheGetSync` for short CLI scripts.
- **Typed Errors:** `MnemoError`, `WrongPassphraseError`, `LockedError`, `ReadOnlyError`, `NotFoundError`, `EmbedderMismatchError`, `UnsupportedError`, and more. Concurrent `Promise.all` calls serialize safely over an internal `Arc<Mutex<Option<...>>>`.

## Multi-Brain Federation (`BrainSet`)

Combine a project brain with a read-only personal or team playbook without mixing trust boundaries:

```ts
import { BrainSet } from 'mnemo-engine';

const brains = await BrainSet.open('project.mnemo', process.env.MNEMO_PASSPHRASE!);
try {
  await brains.attach('personal', 'personal.mnemo', {
    mode: 'ro',
    passphrase: process.env.PERSONAL_PASSPHRASE!,
  });
  const res = await brains.recallText('preferred release checklist', { topK: 5 });
  console.log(res.hits);
} finally {
  await brains.close();
}
```

Writes to `:ro` attachments throw `ReadOnlyError` and never silently fall back to the primary brain.

## Decision Provenance (`confirm`, `why`, `brief`)

Separate authoritative confirmed `[Fact]` records from working hypotheses, query deterministic decision lineage, and emit privacy-safe Markdown briefs (always excluding `private` records and redacting secrets and home paths):

```ts
await db.confirm('decision.auth', { refs: ['file:src/auth.ts', 'pr:42'], confirmedBy: 'alice' });

const lineage = await db.why('file:src/auth.ts'); // status: 'known' | 'unknown_unconfirmed_only' | 'unknown'
const handoff = await db.brief({ pr: true, budgetBytes: 8192 });
console.log(handoff.markdown);

// Atomic multi-key provenance commit + zero-omission pinned invariants + read-only policy inspection (v0.28):
const report = await db.commitDeltas({
  eventId: 'rel-0280-1',
  commitMessage: 'Record release invariants',
  facts: [
    { key: 'rule.tags', content: 'Never push tags without CI green.', confirm: true, pinned: true, pinScope: 'release' },
  ],
});
const pinned = await db.pinned({ scope: 'release' });
const { policy, mergeConflict } = await db.policy();
```

## OpenClaw Memory Plugin (`mnemo-engine/openclaw`)

`mnemo-engine` ships a drop-in OpenClaw `memory` plugin (`openclaw.plugin.json` + `mnemo-engine/openclaw`) backed by a single AES-256-GCM encrypted `.mnemo` file with **zero cloud API keys** and **zero external vector database**:

```bash
openclaw plugins install npm:mnemo-engine
openclaw plugins inspect emnemo --runtime --json
```

Activate in `openclaw.json`:

```json
{
  "plugins": {
    "slots": { "memory": "emnemo" },
    "entries": {
      "emnemo": {
        "enabled": true,
        "config": {
          "dbPath": "~/.openclaw/memory/emnemo.mnemo",
          "passphraseEnv": "MNEMO_PASSPHRASE"
        }
      }
    }
  }
}
```

Provides `memory_recall`, `memory_store`, `memory_forget`, and `memory_why`, bounded `<emnemo-memories>` auto-recall (`before_prompt_build`), encrypted thread archiving and deterministic capture (`agent_end`), incognito-session skip, `providerRuntime` authority isolation, headless `0o600` fallback keyfile ergonomics, and shared-mode live inspection via `mnemo inspect` / `mnemo render --wiki`. Programmatic usage is also available via `import plugin, { createOpenClawPlugin } from 'mnemo-engine/openclaw'`.

## Official Zero-Dependency Framework Subpaths

All framework adapters are bundled as zero-dependency subpath exports (all peer dependencies are optional):

- **`mnemo-engine/openclaw`** — Drop-in OpenClaw memory slot plugin (`emnemo`) with `createOpenClawPlugin(opts?)` and bundled `openclaw.plugin.json`.
- **`mnemo-engine/vercel-ai`** — Vercel AI SDK v5/v6 `mnemoTools(db, opts?)` (pure JSON Schema `inputSchema`, zero Zod dependency, optional `schemaFactory: jsonSchema`) and `mnemoMiddleware(db, opts?)` (`specificationVersion: 'v2' | 'v3'` for `transformParams` recall injection and `wrapGenerate` encrypted caching).
- **`mnemo-engine/langgraph`** — LangGraph.js `BaseStore`-compatible `MnemoStore` (`get`, `put`, `delete`, `search`, `listNamespaces`, `batch`) with strict segment-boundary namespace isolation (`['user_1']` never matches `['user_10']`).
- **`mnemo-engine/agents`** — Canonical `mnemoToolDefinitions(db)` plus zero-dependency converters `toOpenAIAgentsTools(db)` (`@openai/agents`) and `toMastraTools(db)` (`@mastra/core`).

For copy-paste recipes across OpenClaw, Hermes Agent, TypeScript, Python, and Claude Agent SDK (via native `mnemo serve --mcp`), see [`docs/integrations.md`](https://github.com/toarchkumar/mnemo/blob/main/docs/integrations.md).

## Platform Notes (glibc / Alpine Linux)

Linux prebuilt binaries target **glibc `<= 2.35`** (Ubuntu 22.04+, Debian 12+, AWS Lambda, Docker `node:22-slim`). Prebuilt Alpine / musl (`linux-*-musl`) and `win32-arm64` binaries are not shipped:

- Use a glibc-based container image such as `node:22-slim`, **or**
- Build from source with Rust (`>= 1.94`): `cargo build --release --manifest-path mnemo/bindings/node/Cargo.toml` and point `MNEMO_NATIVE_PATH` to the compiled `.node` binary.

## Security & License

- **Encryption:** AES-256-GCM per page, Argon2id key derivation (or 32-byte raw keys / OS Keychain), and passphrases are zeroized in Rust and never echoed in JavaScript `Error` messages.
- **License:** [Apache-2.0](https://github.com/toarchkumar/mnemo/blob/main/LICENSE)
