# Memory Nemo (MNemo)

[![CI](https://github.com/toarchkumar/mnemo/actions/workflows/ci.yml/badge.svg)](https://github.com/toarchkumar/mnemo/actions/workflows/ci.yml)
[![PyPI](https://img.shields.io/pypi/v/mnemo-engine)](https://pypi.org/project/mnemo-engine/)
[![crates.io](https://img.shields.io/crates/v/mnemo-engine)](https://crates.io/crates/mnemo-engine)
[![MCP Registry](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fregistry.modelcontextprotocol.io%2Fv0%2Fservers%2Fio.github.toarchkumar%252Fmnemo%2Fversions%2Flatest&query=%24.server.version&label=MCP%20Registry)](https://registry.modelcontextprotocol.io/v0/servers?search=io.github.toarchkumar/mnemo)
[![PyPI downloads](https://img.shields.io/pypi/dm/mnemo-engine?label=PyPI%20downloads)](https://pypi.org/project/mnemo-engine/)
[![crates.io downloads](https://img.shields.io/crates/d/mnemo-engine?label=crates.io%20downloads)](https://crates.io/crates/mnemo-engine)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue)](LICENSE)

**Shared memory and decision provenance for your coding agents.** Works
alongside `CLAUDE.md`, skills, and your repo docs — adding searchable session
memory, decision provenance, and parallel-session coordination in one encrypted
`.mnemo` file without turning Markdown into a junk drawer. Across seven editors
with no server, no account, and zero extra API keys.

Keep static rules in `CLAUDE.md` / `AGENTS.md` and canonical specs in git
Markdown. Everything your agents learn, supersede, and coordinate along the way
goes into `.git/mnemo/project.mnemo` (and optionally an attached personal brain
at `~/.mnemo/personal.mnemo`), encrypted locally and free under Apache-2.0.

```sh
curl -fsSL https://emnemo.com/install.sh | sh
mnemo onboard                 # wires all detected editors; shows the plan, asks once
mnemo onboard --with-personal # also attaches ~/.mnemo/personal.mnemo read-only
mnemo watch                   # live terminal view of your agents, tasks and brain
mnemo inspect                 # browse memories, history and findings in your browser
```

![mnemo watch on a demo brain: the emnemo sealed-file padlock mark, milestone progress bar, aligned live agent and waiter statuses, active and queued tasks, and unread inbox and findings summary.](docs/img/watch.png)

## Three layers

1. **Memory and decision provenance you can search.**
   - Every session is saved into its own thread and searched by meaning and
     exact keywords together (`mnemo recall`, `mnemo thread search`).
   - Keyed facts keep full supersession history (`history <key>`) plus typed
     artifact refs (`--ref file:…`, `git:…`, `pr:…`, `doc:…`), links, and
     staleness checks (`mnemo stale`, `mnemo doctor`, `mnemo dedupe`).
   - **Seven editors out of the box:** `mnemo onboard` wires Claude Code,
     Cursor, Antigravity, OpenAI Codex, VS Code (Copilot), Windsurf / Devin
     Desktop, and Gemini CLI — with MCP tools, hooks where supported, and
     `mnemo import --from claude-memory|markdown` for one-command migration.
   - **Attached brains:** keep global personal preferences or read-only team
     playbooks beside a project brain (`--attach`) while preserving one file =
     one trust boundary.
2. **Agents sharing work.**
   - Multiple sessions on one machine coordinate through the same encrypted file
     with a dependency-aware task queue, inbox, file claims, and triaged review
     findings (`mnemo watch` in the terminal, `mnemo inspect` in the browser,
     `mnemo export --git` for a commit-safe markdown backup).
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
- **Readable and git-diffable, not a black box:** run `mnemo export --git` to
  commit a redacted `docs/brain.md` snapshot in Git, `mnemo brief --pr` for PR
  decision summaries, `mnemo snapshots diff` for commit-to-commit deltas, or
  `mnemo inspect` to browse locally in your browser.
- **Multi-machine, teammates, and cloud agents:** committed `docs/brain.md`
  gives teammates and cloud-scheduled agents immediate read access via
  `git clone`; built-in `mnemo sync` moves E2EE change sets over iCloud Drive,
  Dropbox, Syncthing, or a NAS; and a zero-trust hosted encrypted relay for
  live teams and devices is coming next
  ([join the waitlist](https://forms.gle/zBrWaECk4L7By4Bc6)).
- **Preamble budget control:** tune SessionStart injection with
  `mnemo onboard --hook-budget 1500` (benchmarked avg `716 B` injected at an
  8 KB cap), or pass `mnemo onboard --no-start-hook` (or `--hook-budget 0`)
  for `0 B` SessionStart preamble while keeping MCP tools, passive capture,
  and edit guardrails wired.

**When `CLAUDE.md` alone is enough:** one short session on a small project.
MNemo pays off once sessions accumulate, decisions evolve across commits, or
several agents share a repository. Site: **[emnemo.com](https://emnemo.com/)**
(`emnemo` is the company and site; the engine package is `mnemo-engine`, and
the CLI is `mnemo`).

## Install & quick start

```sh
# CLI & MCP server (macOS / Linux; PowerShell: irm https://emnemo.com/install.ps1 | iex)
curl -fsSL https://emnemo.com/install.sh | sh

# Libraries (module/crate identifier: mnemo_engine)
pip install mnemo-engine
cargo add mnemo-engine
# Node.js / TypeScript (NAPI-RS v3): see mnemo/bindings/node/README.md & docs/integrations.md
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
    db.remember_text("the current release is v0.28.0", "semantic", key="current-release")
    for hit in db.recall_text("which theme does the user like?", top_k=5):
        print(round(hit["score"], 3), hit["content"])
```

Full API, CLI, integration, format, and security docs live in
[`mnemo/README.md`](mnemo/README.md),
[`mnemo-python/README.md`](mnemo-python/README.md),
[`mnemo/bindings/node/README.md`](mnemo/bindings/node/README.md), and
[`docs/integrations.md`](docs/integrations.md).

## What's new in v0.28.0: hardened state & privacy boundaries

- **Atomic provenance commits (`mnemo commit --from-json`).** Batch multiple
  keyed facts, essence updates, and turns in one atomic WAL commit with full
  provenance (`refs`, `links`, `epistemic`, `confirm`, `as_of`, `review_by`,
  `expires`, `pinned`), duplicate-key rejection, strict `event_id` replay
  idempotency, `--dry-run`, and coupled sibling lineage in `mnemo history` and
  `mnemo why`.
- **Enforceable inside-brain privacy policy & hard-deny edit guards.** Store
  tamper-guarded rules (`mnemo policy`, encrypted inside `.mnemo`, TTY-gated
  downgrades, fail-closed sync) plus workspace `.mnemoignore`: precision-first
  pure-Rust PII/secret `reject` or `redact` enforcement across writes, imports,
  and hooks (zero new core `regex` crate), and opt-in `protect.read_only` hard
  denies in `PreToolUse` across all 5 hook-capable editors.
- **Zero-omission pinned invariants & canonical links.** Pin hard constraints
  (`--pin` / `--pin-scope`) with deterministic `mnemo pinned` (loud overflow
  errors, never silent truncation; graceful `[PINNED OVERFLOW]` banner in
  `mnemo boot`), and link external Markdown/CSV/SQLite ledgers via
  `mnemo link --role canonical` (stat-only `< 1 ms` boot, `<= 50 MiB`
  stream-hash drift checks in `stale`/`doctor`).
- **Template-free `mnemo render` & zero-preamble onboarding.** Export live
  prefixed or pinned facts to diff-clean Markdown or OWASP-safe CSV
  (`VisibilitySet::DEFAULT`, secret/PII/home-path redacted, atomic `--out`),
  wire zero-preamble sessions with `mnemo onboard --no-start-hook` /
  `--hook-budget 0`, and inspect the refreshed 27-line [`llms.txt`](llms.txt).

See **[CHANGELOG.md](CHANGELOG.md)** for the complete release history back to v0.1.

## Performance & public benchmarks

Measured with **`v0.26.0`** (format v9, Apple M1 Pro, release build, 384-dim
vectors, AES-256-GCM; full reproducible suite & methodology in
[`docs/benchmarks.md`](docs/benchmarks.md), raw data in
[`benchmarks/results/`](benchmarks/results/) and
[`test/scripts/perf_v0.26.0.json`](test/scripts/perf_v0.26.0.json)):

| Operation | 1K memories | 10K | 100K |
|---|---:|---:|---:|
| Open with OS keychain raw key | 0.36 ms | 2.83 ms | 26.13 ms |
| Open with passphrase (Argon2id) | 15.65 ms | 18.21 ms | 40.83 ms |
| First search after open | 0.64 ms | 4.39 ms | 12.32 ms |
| Warm search | 0.23 ms | 2.41 ms | 2.55 ms |
| Durable write (single / batch of 100) | 14.2 ms / 0.20 ms | 12.0 ms / 0.16 ms | 14.5 ms / 0.34 ms |
| Resident RAM (handle RSS) | 3.8 MB | 20.1 MB | 112.9 MB |
| Disk per memory (AES-256-GCM) | 1.48 KB | 1.39 KB | 1.51 KB |

**Head-to-head against local baselines** (identical 384-dim local embeddings,
zero API keys; run `python3 benchmarks/run.py --full`):
- **Latest-Truth@1 / Stale-Leak Rate:** `mnemo v0.26.0` achieves **`95.8%` / `0.0%`**
  vs `SQLite FTS5 + cosine RRF` (`33.3%` / `33.3%`) and `markdown + ripgrep` (`79.2%` / `32.5%`).
- **`[Unknown]` Abstention / False-Abstention:** **`100.0%` / `0.0%`** vs `0.0%` on vector/RRF SQLite.
- **Context & storage:** **`716 B`** avg injected at an 8 KB budget (**99.0% smaller** than
  full `CLAUDE.md`); **`1,757 B/rec`** encrypted (**31% smaller** than unencrypted SQLite+RRF);
  `compact` folds **80.0%** of marker-only turns.
- **Public `LongMemEval-S` (100 stratified questions):** **`0.886` R@5** (`1.000` Temporal,
  `0.917` Knowledge-Update) and **`0.692` Abstention AUROC** (+9.7 pp over SQLite+RRF;
  plaintext float32 SQLite+RRF edges unversioned R@5 at `0.900`).

Exact-key cache hit: `1.07 µs`; 384-dim semantic cache hit: `0.37 ms`. See
[`docs/benchmarks.md`](docs/benchmarks.md) for all four tables and where simpler
baselines win.

## For AI agents

Every `.mnemo` file is self-describing — run `mnemo about <file>` (or
`db.about()` in Python) to inspect its embedder, conventions, and counts.
Working on this repository itself? Start at [`AGENTS.md`](AGENTS.md) and
[`docs/dev-guide.md`](docs/dev-guide.md).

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
