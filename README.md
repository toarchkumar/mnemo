# emnemo

[![CI](https://github.com/toarchkumar/mnemo/actions/workflows/ci.yml/badge.svg)](https://github.com/toarchkumar/mnemo/actions/workflows/ci.yml)
[![PyPI](https://img.shields.io/pypi/v/mnemo-engine)](https://pypi.org/project/mnemo-engine/)
[![npm](https://img.shields.io/npm/v/mnemo-engine)](https://www.npmjs.com/package/mnemo-engine)
[![crates.io](https://img.shields.io/crates/v/mnemo-engine)](https://crates.io/crates/mnemo-engine)
[![MCP Registry](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fregistry.modelcontextprotocol.io%2Fv0%2Fservers%2Fio.github.toarchkumar%252Fmnemo%2Fversions%2Flatest&query=%24.server.version&label=MCP%20Registry)](https://registry.modelcontextprotocol.io/v0/servers?search=io.github.toarchkumar/mnemo)
[![PyPI downloads](https://img.shields.io/pypi/dm/mnemo-engine?label=PyPI%20downloads)](https://pypi.org/project/mnemo-engine/)
[![crates.io downloads](https://img.shields.io/crates/d/mnemo-engine?label=crates.io%20downloads)](https://crates.io/crates/mnemo-engine)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**Drop-in local encrypted memory and decision provenance for coding agents.**
One fast Rust binary — zero daemon, zero account, zero extra API keys. Works
alongside `CLAUDE.md`, skills, and your repo docs to remember decisions,
lineage, and past sessions across **eight editors and every Git worktree** in
one encrypted `.mnemo` file without turning Markdown into a junk drawer.

Keep static rules in `CLAUDE.md` / `AGENTS.md` and canonical specs in git
Markdown. Everything your agents learn, supersede, and coordinate along the way
goes into `.git/mnemo/project.mnemo` (and optionally an attached personal brain
at `~/.mnemo/personal.mnemo`), encrypted locally under Apache-2.0.

```sh
curl -fsSL https://emnemo.com/install.sh | sh
mnemo onboard                 # wires editors + auto-bootstraps git reverts, ADRs & Claude memory
mnemo why <file>              # works in 30 seconds on an existing repo
mnemo render --wiki docs/mem  # optional: Obsidian & GitHub-compatible Markdown wiki mirror
mnemo inspect                 # browse memories, lineage, history and confirm hypotheses locally
```

**Zero homework on Day 1** — whether you run `mnemo onboard` yourself or point
any coding agent at this repo (Claude Code, Cursor, Antigravity, Codex, VS Code,
Devin/Windsurf, Gemini CLI, or T3 Code; see [For AI agents](#for-ai-agents)):

- **Existing project:** `mnemo onboard` automatically mines local `git log`
  reverts (`dead_end.git.*`), rationale commits (`decision.git.*`), ADRs, and
  Claude auto-memory in `<3s` (zero API keys, redacted, staged as `[Hypothesis]`),
  and prints `Try it now: mnemo why <file>` right away. Re-run anytime with
  `mnemo absorb` (`--no-bootstrap` to skip).
- **New project or non-git folder:** run `mnemo onboard` (works in git repos,
  non-git folders via `.mnemo/project.mnemo`, and cloud-synced folders like
  iCloud Drive / Dropbox via automatic local storage or `--brain <PATH>`), then
  record your project's `intent` (`mnemo essence add --project --section intent
  --text "…"`) and initial stack decision (`mnemo remember --key decision.stack
  --confirm --text "…"`).

![emnemo CLI demo: remembering a decision with file refs, superseding it cleanly, and asking mnemo why to get verified provenance with zero stale leaks.](docs/img/demo.gif)

## Three layers

1. **Memory and decision provenance you can search.**
   - Every session is saved into its own thread and searched by meaning and
     exact keywords together (`mnemo recall`, `mnemo thread search`).
   - Keyed facts keep full supersession history (`history <key>`) plus typed
     artifact refs (`--ref file:…`, `git:…`, `pr:…`, `doc:…`), links, and
     staleness checks (`mnemo stale`, `mnemo doctor`, `mnemo dedupe`).
   - **Eight editors out of the box:** `mnemo onboard` wires Claude Code,
     Cursor, Antigravity, OpenAI Codex, VS Code (Copilot), Windsurf / Devin
     Desktop, Gemini CLI, and [**T3 Code**](docs/integrations.md#7-t3-code-cross-worktree-shared-brain)
     (shared memory across every isolated T3 Git worktree) — with MCP tools,
     hooks that automatically stage negative memory (`dead_end.*`) and explicit
     user corrections (`lesson.*`) with zero API keys, and `mnemo absorb` /
     `mnemo import --from git|claude-memory|markdown`.
   - **Attached brains:** keep global personal preferences or read-only team
     playbooks beside a project brain (`--attach`) while preserving one file =
     one trust boundary.
2. **Agents sharing work.**
   - Multiple sessions on one machine coordinate through the same encrypted file
     with a dependency-aware task queue, inbox, file claims, and triaged review
     findings (`mnemo watch` in the terminal, `mnemo inspect` in the browser,
     `mnemo export --git` for a commit-safe markdown backup).

   ![mnemo watch on a demo brain: the emnemo sealed-file padlock mark, milestone progress bar, aligned live agent and waiter statuses, active and queued tasks, and unread inbox and findings summary.](docs/img/watch.png)
3. **The encrypted engine underneath.**
   - Page-level AES-256-GCM encryption, WAL crash safety, restorable snapshots,
     OS keychain keys with recovery codes, shared multi-process locks, a
     built-in local CPU embedder, and an LLM/tool result cache — at ~1.5 KB per
     memory, available from Rust, Python, Node.js/TypeScript, Swift, and Kotlin.

## How it fits an existing `CLAUDE.md` / Markdown setup

- **Three-bucket division of labor:** static rules and skills stay in
  `CLAUDE.md` / `SKILL.md`; canonical specs and tables stay in git Markdown;
  living session recall, `mnemo why` / `history` lineage, and parallel-session
  tasks, claims, and inbox live in `.mnemo`.
- **Readable and git-diffable, not a black box:** run `mnemo render --wiki <dir>`
  for a 5-file Obsidian- and GitHub-compatible Markdown wiki mirror
  (`index.md`, `decisions.md`, `dead-ends.md`, `invariants.md`, `hypotheses.md`),
  `mnemo export --git` to commit a redacted `docs/brain.md` snapshot in Git,
  `mnemo brief --pr` for PR decision summaries, `mnemo snapshots diff` for
  commit-to-commit deltas, or `mnemo inspect` to browse locally in your browser.
- **Multi-machine, teammates, and worktrees:** every linked Git worktree shares
  `<git-common-dir>/mnemo/project.mnemo` automatically; committed
  `docs/brain.md` gives teammates and cloud-scheduled agents read access via
  `git clone`; and built-in `mnemo sync` moves E2EE change sets over iCloud
  Drive, Dropbox, Syncthing, or a NAS.
- **Preamble budget control:** tune SessionStart injection with
  `mnemo onboard --hook-budget 1500` (benchmarked avg `716 B` injected at an
  8 KB cap), or pass `mnemo onboard --no-start-hook` (or `--hook-budget 0`)
  for `0 B` SessionStart preamble while keeping MCP tools, passive capture,
  and edit guardrails wired.

**When `CLAUDE.md` alone is enough:** one short session on a small project.
emnemo pays off once sessions accumulate, decisions evolve across commits, or
several agents share a repository. Site: **[emnemo.com](https://emnemo.com/)**
(`emnemo` is the product; `mnemo-engine` is the package on PyPI, npm, and
crates.io; `mnemo` is the CLI).

## Install & quick start

```sh
# CLI & MCP server (macOS / Linux; PowerShell: irm https://emnemo.com/install.ps1 | iex)
curl -fsSL https://emnemo.com/install.sh | sh

# Libraries & drop-in agent plugins (zero mandatory dependencies)
pip install mnemo-engine                 # Python SDK + Hermes Agent (`memory.provider: emnemo`)
npm install mnemo-engine                 # Node.js/TS SDK + Vercel AI / LangGraph / OpenAI Agents / Mastra
openclaw plugins install npm:mnemo-engine # OpenClaw memory slot (`plugins.slots.memory = "emnemo"`)
cargo add mnemo-engine                   # Rust crate (`mnemo_engine`)
```

The install script checks SHA-256 and GitHub SLSA attestations, installing to
`~/.local/bin` without sudo (`cargo binstall mnemo-engine` also works; source
builds use `cargo install mnemo-engine --features keychain,embed-candle`).
Mobile packages (current `0.20.0`):
[Swift PM](https://github.com/toarchkumar/mnemo-swift) and
[Android Maven Central](mnemo/bindings/kotlin/README.md).

```python
import mnemo_engine

with mnemo_engine.open("agent.mnemo") as db:  # key comes from OS keychain
    db.use_builtin_embedder()
    db.remember_text("the user prefers dark mode", "semantic", importance=0.8)
    db.remember_text("the current release is v0.33.0", "semantic", key="current-release")
    for hit in db.recall_text("which theme does the user like?", top_k=5):
        print(round(hit["score"], 3), hit["content"])
```

Full API, CLI, integration, format, and security docs live in
[`mnemo/README.md`](mnemo/README.md),
[`mnemo-python/README.md`](mnemo-python/README.md),
[`mnemo/bindings/node/README.md`](mnemo/bindings/node/README.md), and
[`docs/integrations.md`](docs/integrations.md).

## What's new in v0.33.0: lossless v9 compression, cloud-safe workspaces & session retros

- **Zero-format-bump `v9` lossless compression & retention (`v0.33.0`).**
  Per-record isolated write-time zstd-3 (`>= 256 B`), time-bucketed snapshot
  retention (`16` dense → `1/hr` for `24h` → `1/day` for `7d` → `1/wk` for `30d`),
  and shared-sentinel vectorless bookkeeping rows shrink encrypted brain size
  **11–16% by default** with `0` recall loss and 100% `v0.16–v0.32`
  compatibility — while opt-in BM25-only turns (`embed_turns: false` and
  `mnemo compact --drop-turn-vectors`) cut turn-heavy brains by up to **45%**
  while keeping every semantic fact at exact `fp16` precision.
- **Zero-API-key session retrospectives (`v0.32.3`).**
  Bundled `mnemo-retro` skill across Claude Code, Antigravity, and Codex plus a
  read-only MCP `retro` prompt synthesize evidence-grounded lessons, dead ends,
  and drift checks directly from your brain without extra API keys.
- **Cloud-safe folders & non-git workspaces (`v0.32.0`, `v0.31.2`).**
  `mnemo onboard` works in non-git workspaces (`.mnemo/project.mnemo`) and
  automatically binds cloud-synced folders (iCloud Drive, OneDrive, Dropbox,
  macOS `~/Desktop` & `~/Documents`) to local disk via `~/.mnemo/workspaces.json`
  — or choose any path with `mnemo onboard --brain <PATH>`, relocate anytime
  with `mnemo brain move`, and manage bindings with `mnemo workspaces`.
- **Drop-in OpenClaw & Hermes Agent memory plugins (`v0.31.x`).**
  Shipped directly inside `mnemo-engine` on npm/ClawHub (`openclaw plugins
  install npm:mnemo-engine`, `plugins.slots.memory = "emnemo"`) and PyPI
  (`pip install mnemo-engine`, `memory.provider: emnemo`) with zero mandatory
  dependencies, zero cloud API keys, profile-scoped secret isolation, and live
  `mnemo inspect` / `mnemo render --wiki` alongside both platforms
  ([Sections 8 & 9](docs/integrations.md#8-openclaw-openclaw-plugins-install-npmmnemo-engine)).
- **Zero-homework Day-1 memory, negative memory & Markdown wiki (`v0.30.0`).**
  `mnemo onboard` and `mnemo absorb` mine local git reverts, rationale commits,
  ADRs, and Claude auto-memory in `<3s` with zero API keys; hooks auto-stage
  `dead_end.*` & `lesson.*` rules (`--no-auto-stage` / `MNEMO_AUTO_STAGE=off`);
  and `mnemo render --wiki <dir>` projects a 5-file Obsidian & GitHub Markdown
  wiki mirror (also via Python `db.render_wiki()` and Node `db.renderWiki()`).

See **[CHANGELOG.md](CHANGELOG.md)** for the complete release history back to v0.1.

## Performance & public benchmarks

Measured with **`v0.31.0`** (format v9, Apple M1 Pro, release build, 384-dim
vectors, AES-256-GCM; full 5-table reproducible suite & methodology in
[`docs/benchmarks.md`](docs/benchmarks.md), raw data in
[`benchmarks/results/`](benchmarks/results/) and
[`test/scripts/perf_v0.31.0.json`](test/scripts/perf_v0.31.0.json)):

| Operation | 1K memories | 10K | 100K |
|---|---:|---:|---:|
| Open with OS keychain raw key | 0.38 ms | 2.78 ms | 25.73 ms |
| Open with passphrase (Argon2id) | 16.20 ms | 17.77 ms | 40.56 ms |
| First search after open | 0.65 ms | 4.31 ms | 12.03 ms |
| Warm search | 0.23 ms | 2.46 ms | 2.54 ms |
| Durable write (single / batch of 100) | 15.9 ms / 0.20 ms | 14.0 ms / 0.23 ms | 13.6 ms / 0.51 ms |
| Resident RAM (handle RSS) | 3.8 MB | 19.0 MB | 111.8 MB |
| Disk per memory (AES-256-GCM) | 1.48 KB | 1.39 KB | 1.51 KB |

**Head-to-head against local baselines** (identical 384-dim local embeddings,
zero API keys; run `python3 benchmarks/run.py --full`):
- **Track A — Latest-Truth@1 / Stale-Leak Rate:** `emnemo v0.31.0` achieves **`95.8%` / `0.0%`**
  vs `SQLite FTS5 + cosine RRF` (`33.3%` / `33.3%`) and `markdown + ripgrep` (`79.2%` / `32.5%`).
- **Track C — Longitudinal 4-Age-Bucket (`0–3m`, `3–12m`, `1–2y`, `2y+`):** **`100.0%` Latest-Truth@1 / `0.0%` Stale-Leak** across all 4 age buckets vs `100.0%` Stale-Leak on every indexed baseline (`SQLite+RRF` `58.3%`, `markdown+ripgrep` `83.3%`).
- **`[Unknown]` Abstention / False-Abstention:** **`100.0%` / `0.0%`** vs `0.0%` on vector/RRF SQLite.
- **Context & storage:** **`716 B`** avg injected at an 8 KB budget (**99.0% smaller** than
  full `CLAUDE.md`); **`1,757 B/rec`** encrypted (**31% smaller** than unencrypted SQLite+RRF);
  `compact` folds **80.0%** of marker-only turns.
- **Track B — Public `LongMemEval-S` (100 stratified questions):** **`0.886` R@5** (`1.000` Temporal,
  `0.917` Knowledge-Update) and **`0.692` Abstention AUROC** (+9.7 pp over SQLite+RRF;
  plaintext float32 SQLite+RRF edges unversioned R@5 at `0.900`).

Exact-key cache hit: `1.04 µs`; 384-dim semantic cache hit: `0.365 ms`. `v0.33.0`
keeps format `v9` and exact `fp16` recall untouched while reducing encrypted
disk per memory an additional `11–16%` by default (down to `~1.23 KB/mem` at
10K, or up to `-45%` on turn-heavy brains with `--drop-turn-vectors`). See
[`docs/benchmarks.md`](docs/benchmarks.md) for all five tables and where simpler
baselines win.

## For AI agents

**To onboard a user's project into emnemo** (new or existing git repo or local
folder — yields the exact same result as running `mnemo onboard` interactively):

```text
Install mnemo with `curl -fsSL https://emnemo.com/install.sh | sh`, then run `mnemo onboard --yes` (using `~/.local/bin/mnemo` if not yet on PATH) in this workspace. On an existing git repo this wires your editors and auto-bootstraps local git reverts, rationale commits, ADRs, and Claude memory as `[Hypothesis]` (and automatically stores the brain on local disk if the folder is cloud-synced); on a brand-new or non-git workspace, record the project's initial `intent` essence item and `decision.stack` fact. Pass on every `human step:` and `Try it now:` line word for word.
```

Every `.mnemo` file is self-describing — run `mnemo about <file>` (or
`db.about()` in Python / `await db.about()` in Node.js) to inspect its embedder,
conventions, and counts. Machine-readable guide: [`llms.txt`](llms.txt) and
[`llms-full.txt`](llms-full.txt). Working on this repository itself? Start at
[`AGENTS.md`](AGENTS.md) and [`docs/dev-guide.md`](docs/dev-guide.md).

## Known limitations

- **Privacy policy & guardrails are application-layer defenses:** `mnemo policy`
  enforces secret/PII `reject`/`redact` across writes, imports, and hooks and
  hard-denies `protect.read_only` file edits in `PreToolUse`, but pasted secrets
  outside configured patterns remain best-effort and OS permissions (`chmod` /
  `chflags`) remain the kernel sandbox.
- **Visibility is a filter, not per-user crypto:** everyone holding a file's
  key can decrypt all records in that file; use separate `.mnemo` files +
  `--attach` for separate trust boundaries.
- **Compaction holds the write lock** for its duration (~175 s at 100K
  memories), and keyed history currently has no automatic per-key retention cap.
- **Mobile bindings (`0.20.0`)** cover core memories, recall, threads, essence,
  and exact-key cache (not semantic cache, snapshots, or rekey yet).

## Repository layout & license

```
mnemo/         Rust engine, CLI, MCP server, Node/Swift/Kotlin bindings, benchmarks, tests
mnemo-python/  Python bindings (PyO3 + maturin), published as mnemo-engine
docs/          dev-guide, design specs, brain backup, demo assets
AGENTS.md      multi-agent coordination rules for this repo
CHANGELOG.md   full release history
```

Apache-2.0. See [LICENSE](LICENSE).
