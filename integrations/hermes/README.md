# emnemo — Encrypted Local Memory & Decision Provenance for Hermes Agent

**emnemo** (powered by [`mnemo-engine`](https://pypi.org/project/mnemo-engine/)) gives Hermes Agent persistent, AES-256-GCM encrypted local memory and deterministic decision provenance in a **single portable `.mnemo` file** — with built-in CPU embeddings (`Snowflake/snowflake-arctic-embed-xs`), **zero cloud API keys**, **zero external vector database**, and **zero background servers**.

## Install

Install via Hermes Marketplace or directly from PyPI:

```bash
# Via Hermes Marketplace:
hermes plugins install emnemo

# Or directly via pip (auto-discovered via `hermes_agent.memory_providers`):
pip install mnemo-engine
```

Then enable `emnemo` in `~/.hermes/config.yaml`:

```yaml
memory:
  provider: emnemo
```

For `plugins.isolation: host`, copy [`integrations/hermes/__init__.py`](./__init__.py) to `$HERMES_HOME/plugins/emnemo/__init__.py`.

## Keys & Storage

By default, each Hermes profile gets its own strictly isolated AES-256-GCM encrypted brain at `$HERMES_HOME/emnemo/memory.mnemo` (zero module-level mutable state; safe under concurrent multi-profile gateway multiplexing). If you configure a custom `db_path` (via `hermes memory setup` in `$HERMES_HOME/emnemo/config.json`) or `MNEMO_HERMES_DB`, the `.mnemo` brain — and, when headless fallback is used, the optional `0o600` `.key` file — live at/beside that configured path (still refusing git checkouts by default unless `allow_git_keyfile` is explicitly enabled).

Secrets and profile overrides (`MNEMO_PASSPHRASE`, custom `passphrase_env`, `MNEMO_KEY`, `MNEMO_HERMES_DB`) are resolved strictly through Hermes's profile-scoped `agent.secret_scope.get_secret(...)` API (zero direct `.env` file reads and never falling back to process-wide `os.environ` when running inside Hermes; standalone mode outside Hermes reads `os.environ`):

1. `MNEMO_PASSPHRASE` (or custom `passphrase_env` in `$HERMES_HOME/emnemo/config.json`) or `MNEMO_KEY` (32 raw bytes or 64 hex characters).
2. OS Keychain (when reopening an existing brain).
3. Headless fallback: atomically creates a `0o600` 32-byte keyfile at `$HERMES_HOME/emnemo/.key` by default, or `<db_path parent>/.key` when a custom `db_path` / `MNEMO_HERMES_DB` is configured (`O_CREAT | O_EXCL`, refusing `.git` checkouts by default unless `allow_git_keyfile` is enabled).

Optional overrides: run `hermes memory setup` to configure `$HERMES_HOME/emnemo/config.json` (`db_path`, `passphrase_env`, `max_recall_bytes`, `top_k`, `min_score`, `allow_git_keyfile`), or provide `MNEMO_HERMES_DB` through your Hermes profile's secret scope.

## Live Inspection & Wiki Mirror Alongside Hermes

Because `emnemo` opens the brain in shared mode (`shared=True`), you can inspect memories or export a 5-file Obsidian / GitHub Markdown wiki mirror while Hermes is running:

```bash
# With MNEMO_PASSPHRASE / OS keychain:
mnemo inspect "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"
mnemo render --wiki docs/hermes-memory "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"

# Or with the headless profile keyfile:
mnemo inspect --key-file "${HERMES_HOME:-$HOME/.hermes}/emnemo/.key" \
  "${HERMES_HOME:-$HOME/.hermes}/emnemo/memory.mnemo"
```

## Capabilities & Privacy Disclosure

- **Tools:** `emnemo_recall`, `emnemo_remember`, `emnemo_why`, `emnemo_forget`.
- **Whole-conversation storage (default):** **whole conversations (every user and assistant turn via `sync_turn`) are stored encrypted in the `.mnemo` brain by default** for primary sessions — skipping non-primary contexts (`subagent`, `cron`, `flush`) and redacting known secret patterns before storage. Assistant replies are archived only in encrypted thread storage and never dumped into fact recall.
- **Lifecycle:** bounded `<emnemo-memories>` prefetch framed strictly as untrusted historical data, encrypted whole-conversation thread archiving (`sync_turn`), bounded deterministic `[Hypothesis]` capture (`<= 3`/turn from user turns only), secret redaction before writes, prompt-injection filtering, and non-primary (`agent_context != "primary"`) write suppression.
- **Filesystem & network:** by default stores one AES-256-GCM encrypted `.mnemo` brain (and optional `0o600` `.key` fallback when `MNEMO_PASSPHRASE`, `MNEMO_KEY`, and OS keychain are unavailable) under `$HERMES_HOME/emnemo/`, OR at a user-configured custom `db_path` / `MNEMO_HERMES_DB` (in which case the brain and optional `0o600` keyfile live at/beside that configured path, still refusing git checkouts by default unless `allow_git_keyfile` is enabled). Zero cloud LLM API keys, zero telemetry, zero self-updater, and zero network traffic after the one-time SHA-256-verified built-in CPU embedding model download.

## Verified `v0.31.0` Proof Highlights (Apple M1 Pro, Zero API Keys)

- **Longitudinal Track C (`0-3m` through `2y+`):** **100% (1.000)** Latest-Truth@1 and **0% (0.000)** Stale-Leak across all four fact-age buckets (vs. **100%** stale-leak across every bucket for `ripgrep`, SQLite FTS5, SQLite cosine, and SQLite RRF).
- **Scale & Latency (`100K` encrypted 384-dim memories):** **2.54 ms** warm recall, **1,512 B/mem** on disk, **1.04 µs** exact-key cache hit (960K ops/s).
- Full reproducible suite and JSON artifacts: [`docs/benchmarks.md`](https://github.com/toarchkumar/mnemo/blob/main/docs/benchmarks.md) · Homepage: [emnemo.com](https://emnemo.com/) · License: Apache-2.0.
