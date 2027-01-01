# Changelog

All notable changes to this project are recorded here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Pre-1.0, the minor component carries the breaking-change signal.

## [Unreleased]

## [0.34.0] - 2027-01-01

Minor release delivering PR-native Decision Briefs (`brief --from-export` +
reusable `actions/pr-brief` GitHub Action, `REV-044.3`) and eliminating
redundant recall retries & unnecessary ANN loads (`REV-054.1`; file format
stays `v9`):

### Added

- **Zero-passphrase PR Decision Briefs (`mnemo brief --from-export` & `brief_from_export`):**
  - Read committed `mnemo export --git` Markdown files (e.g. `docs/brain.md`) or
    `mnemo render --wiki` directories (e.g. `docs/memory/`) directly with zero
    `.mnemo` open, zero passphrase/keychain, and zero embedder — enforcing full
    `VisibilitySet::DEFAULT`, non-private, non-system, non-scaffold,
    unverified-`SECURITY` exclusion and `redact::sanitize_for_share` parity.
  - Added `--file <PATH>` (repeatable), `--changed-files <FILE|->` (file or
    stdin), and `--diff <RANGE>` (resolved via `git diff --name-only`) on
    `mnemo brief` and `BriefOptions::{files, diff}` with exact and
    segment-bounded parent-directory matching (`ref_matches_file`).
  - Added `BriefReport::dead_ends` (`#[serde(default)]`) partitioning live
    `dead_end.*` and `lesson.*` records into a dedicated `## Dead Ends Avoided`
    section right after `## Confirmed Decisions`, and capped verbose `[Unknown]`
    changed-file gap lines cleanly at 15 (`+N more changed files without
    confirmed decisions`).
- **Reusable Apache-2.0 GitHub Action (`toarchkumar/mnemo/actions/pr-brief@v0.34.0`):**
  - Composite action (`actions/pr-brief/action.yml` + `pr-brief.mjs`) that
    downloads the platform CLI binary verified strictly against release
    `SHA256SUMS` (constant-time SHA-256 comparison, never unverified
    `curl | sh`), posts or updates a single sticky `<!-- emnemo-pr-brief -->`
    PR comment (skipping empty matches by default), avoids `${{ github.event.* }}`
    shell interpolation, and falls back gracefully to `$GITHUB_STEP_SUMMARY` on
    read-only fork PR tokens. Documented in `docs/integrations.md` Section 12.

### Fixed

- **Recall ANN-bypass & lazy load guard (`REV-054.1`, `mnemo/src/store/recall.rs`):**
  - Computed a shared `ann_bypassed` predicate
    (`req.query.is_empty() || req.confirmed_only || filter_bypasses_ann(&req.filter)`)
    gating both lazy `self.ensure_ann()?` loading and `used_exact_scan`,
    eliminating 3x redundant scans on `confirmed_only` and keyword-only recalls
    and preventing unnecessary ANN index page decryption on fresh handles.

## [0.33.1] - 2026-12-28

Patch release hardening Hermes plugin keyfile & shared-folder permission safety
and updating Clippy lint compatibility for Rust `1.101.0`:

### Added

- **Python `mnemo_engine.key_opens(path, key)`:** read-only header verification
  helper that confirms a 32-byte key decrypts an existing `.mnemo` file's header
  without acquiring the writer lock or creating `.mnemo-shared` sidecar files.

### Fixed

- **Hermes plugin shared-folder & keyfile safety (`ensure_keyfile`, `_ensure_dir_private`):**
  - `_ensure_dir_private` now applies `0o700` strictly to directories newly
    created by the plugin (via `O_RDONLY | O_DIRECTORY | O_NOFOLLOW` +
    `os.fchmod`), preserving permissions on pre-existing shared folders instead of
    tightening them.
  - `ensure_keyfile` now verifies ownership of an existing `.key` file via
    `O_NOFOLLOW | O_NONBLOCK`, `os.geteuid()`, bounded key parsing, and the
    read-only header check `mnemo_engine.key_opens()` (with zero `.mnemo-shared`
    sidecars) before applying `fchmod 0o600`.
- **Rust `1.101.0` Clippy compatibility:** resolved new Clippy lints across
  `mnemo/src/{render.rs,store/merge.rs,sync/core.rs}` and
  `mnemo-python/src/lib.rs` with zero behavioral changes.

## [0.33.0] - 2026-12-24

Minor release delivering zero-format-bump `v9` storage compression, time-bucketed
snapshot retention, vectorless non-semantic bookkeeping rows, and opt-in
BM25-only turns (`REV-014.1` / `REV-045.1`; file format stays `v9` and exact
`fp16` semantic fact vectors remain untouched):

### Added

- **Time-bucketed snapshot retention (`SnapshotRetention::TimeBucketed`):**
  new default `v9` retention policy on `MnemoConfig::snapshot_retention` and
  `Mnemo::set_snapshot_retention` (with `SnapshotRetention::FixedWindow`
  preserved for legacy behavior). Keeps the newest `max_snapshots` (default `16`)
  snapshots dense, then thins older unpinned snapshots to at most 1/hour
  (`<= 24 h`), 1/day (`<= 7 d`), and 1/week (`<= 30 d`), always preserving the
  latest snapshot and the 25% live-page pin cap.
- **Opt-in BM25-only turns (`embed_turns: false` & `compact --drop-turn-vectors`):**
  - `MnemoConfig::embed_turns` and `Mnemo::set_embed_turns` (default `true`):
    set `false` to ingest turns without an embedder, storing turns on the shared
    sentinel slot while keeping keyword/BM25 `--context` turn search and 100%
    exact `fp16` vectors on all facts and decisions.
  - `CompactOptions::drop_turn_vectors`, `CompactReport::dropped_turn_vectors`,
    CLI `mnemo compact --drop-turn-vectors`, and Python
    `compact_file(..., drop_turn_vectors=...)` / `compact_file_with_key(..., drop_turn_vectors=...)`:
    retroactively drop stored turn vectors during compaction (`~44%` total disk
    reduction on turn-heavy brains) while keeping BM25 turn search and exact
    `fp16` fact vectors intact; subsequent normal compactions preserve
    vectorless turns.

### Changed

- **Write-time per-record isolated zstd-3 compression (`DEFAULT_TURN_COMPRESS_AFTER_SECS = 0`):**
  newly written `v9` turns AND facts/records `>= 256 B` now compress immediately
  at write time using strictly per-record isolated zstd-3 frames (zero shared
  context, no static dictionary), keeping compressed bytes only when strictly
  smaller than uncompressed and preserving the `RECORD_PLAIN_MAX` (1 MiB) OOM
  guard and 100% lossless round-trip. Callers may still set
  `set_turn_compress_after(secs > 0)` to defer turn compression.
- **Vectorless non-semantic bookkeeping rows (default ON, 100% `v0.16–v0.32`
  forward-compatible):** internal coordination, link, policy, and essence rows
  (`ROW_KIND_COORDINATION`, `ROW_KIND_THREAD_LINK`, `ROW_KIND_ESSENCE`) now
  share a single file-wide 1-entry sentinel vector slot `(sentinel_page, slot 0)`
  — zero extra vector bytes per row and zero resident `VecColumn` RAM, while
  remaining 100% readable and verifiable by older `v9` binaries (`v0.16.1`,
  `v0.17.2`, `v0.18.1`, `v0.32.3`). Semantic facts and decisions retain exact
  `fp16` vectors (`0.000` recall/MRR/AUROC delta).

## [0.32.3] - 2026-12-23

Patch release adding zero-API-key memory retro workflows (`REV-051.1`) and
hardening Node recall framing & key validation (`MCP06`; file format stays v9):

### Added

- **`mnemo-retro` skill (`integrations/{claude-code,antigravity,codex}/skills/mnemo-retro/SKILL.md`):**
  bundled 3-step zero-API-key memory audit workflow (Deterministic Gather ->
  Parallel 3-Auditor Read-Only Council + Cross-Model Council workflow ->
  Chairman Synthesis + atomic `commit_deltas` with `dry_run: true` human gate),
  enforced byte-identical across all three editors by `tests/plugins.rs`.
- **MCP `retro` prompt (`prompts/list`, `prompts/get`):** strictly read-only
  gather prompt (`since` default `7d`, `budget` default `8192` bytes, max
  `64 KiB`) combining the 3-auditor + Chairman protocol header with
  `consolidate_candidates`, `doctor(verify=false)`, and `stale` (stale,
  unkeyed, expired, and git ref-drifted items under default visibility) inside
  `guide::FRAMING`.

### Security

- **Node SDK recall-label & key hardening (`MCP06` / `CWE-1427`):**
  - `mnemo-engine/vercel-ai`: added `sanitizeRecallLabel` to strip C0/C1/Bidi
    controls, framing delimiters, and case-insensitive recall banners /
    `<emnemo-memories>` tags from `badge` and `key` fields in
    `formatRecallContext`, and hardened `safeContent` case-insensitively.
  - `mnemo-engine/agents`: validated `input.key` in `remember` (shared across
    Vercel AI, OpenAI Agents SDK, and Mastra tools) to reject control chars,
    line breaks, XML/bracket delimiters, and recall framing banners before
    writing.

## [0.32.2] - 2026-12-23

Fast-track patch release publishing the 3 Hermes Agent catalog review fixes
from `v0.32.1` (tag `v0.32.1` was never published to any registry after
upstream `maturin 1.17.0` hit an sdist self-packing loop in `release.yml`,
`PyO3/maturin#3439`; zero Rust core changes, file format stays v9):

### Fixed

- **Hermes Agent provider (`mnemo_engine.integrations.hermes`):** ships the 3
  catalog review fixes (`agent.secret_scope.get_secret`-only resolution with
  all `.env` parsing removed, `RecallStatus(provider_label="emnemo", count=...)`,
  and whole-conversation encrypted storage disclosure).
- **Release packaging (`PyO3/maturin#3439`):** guarded Python sdist builds
  against `maturin>=1.17` self-packing its own temporary tarball by writing
  `sdist` outside the repository (`--out ${{ runner.temp }}/sdist` in
  `.github/workflows/release.yml`), adding `exclude = ["dist/**"]` under
  `[tool.maturin]` in `mnemo-python/pyproject.toml`, and ignoring `dist/` in
  `.gitignore`.

## [0.32.1] - 2026-12-23

Fast-track patch release addressing the final 3 Hermes Agent catalog review
items (`NousResearch/hermes-agent#172284`; zero Rust core changes, file format
stays v9):

### Fixed

- **Hermes Agent provider (`mnemo_engine.integrations.hermes`):**
  - Removed all direct `.env` file reading/parsing and legacy config helpers
    (`_parse_dotenv_stdlib`, `_load_profile_dotenv`, `load_env_file`,
    `_read_foreign_profile_secret_scope`, `hermes_cli.config.get_env_value*`)
    per Hermes plugin Rule 11. Inside Hermes (`agent.secret_scope` /
    `hermes_cli.config` importable), `MNEMO_PASSPHRASE` (or custom
    `passphrase_env`), `MNEMO_KEY`, and `MNEMO_HERMES_DB` now resolve strictly
    via `agent.secret_scope.get_secret(...)`, failing closed (`""`) on
    `(RuntimeError, LookupError)` or foreign `hermes_home` without ever falling
    back to raw `os.environ` (standalone mode outside Hermes continues using
    `os.environ`).
  - Fixed `_build_recall_status` (and `_LocalRecallStatus`) to pass
    `provider_label="emnemo"` and `count=hit_count` to live Hermes
    `agent.memory_provider.RecallStatus(provider_label, count, glyph=...)` so
    Hermes displays `"recalled N memories"` cleanly.
- **Docs & privacy disclosure:** explicitly disclosed that whole conversations
  (every user and assistant turn via `sync_turn`) are stored encrypted in the
  `.mnemo` brain by default for primary sessions (skipping non-primary contexts
  `subagent`/`cron`/`flush` and redacting secrets before storage) in
  `integrations/hermes/README.md`, `integrations/hermes/plugin.yaml`,
  `docs/integrations.md`, and `mnemo-python/README.md`.

## [0.32.0] - 2026-12-22

Minor usability release implementing dedicated local brain folders & cloud-synced
workspace support via a machine-local `~/.mnemo/workspaces.json` registry
(`REV-050.1`), plus T3 Code recipe polish and GitHub Actions hygiene (file
format stays v9; 100% backward compatible for local Git repositories and
existing non-git `.mnemo/project.mnemo` workspaces):

### Added

- **Machine-local workspace registry (`~/.mnemo/workspaces.json`, `REV-050.1`):**
  - Stores canonical `workspace_root -> brain_path` bindings (schema `version: 1`,
    optional `default_brain_dir`, with `MNEMO_BRAIN_DIR` env precedence) written
    atomically with `0600` permissions inside `0700` `~/.mnemo/`.
  - Never writes redirect/pointer files inside any workspace directory and never
    changes permissions on existing user-owned shared parent directories (such as
    `~/Brains` or `$HOME`).
  - Normal local Git repos (`.git/mnemo/project.mnemo`) and local non-git
    workspaces (`.mnemo/project.mnemo`) continue working identically with zero
    entries in `workspaces.json`.
- **`mnemo onboard --brain <PATH>` & cloud-synced auto-local default (`REV-050.1`):**
  - `mnemo onboard --brain <PATH>` works in both Git and non-git workspaces with
    arbitrary filenames and locations (e.g. `~/Brains/finance.mnemo`), creating
    or adopting the file in place, refusing cloud-synced `--brain` targets and
    in-workspace duplicate brains, and preserving both brain and binding on
    `mnemo onboard --undo`.
  - Running `mnemo onboard` on a fresh workspace inside a cloud-synced folder
    (iCloud Drive `Library/Mobile Documents`, `Library/CloudStorage`, or macOS
    `~/Desktop` / `~/Documents` without `*.nosync`) automatically places the
    brain on local disk at `<base_dir>/<slug>-<8hex>.mnemo` (`$MNEMO_BRAIN_DIR`
    > `workspaces.json.default_brain_dir` > `~/.mnemo/brains/`), binds it in
    `~/.mnemo/workspaces.json`, and prints a one-line notice so workspace files
    stay cloud-synced while the encrypted DB and `flock` sidecar stay local.
- **Unified discovery, `.mnemo.nosync` parity & `inspect` reverse lookup (`REV-050.1`):**
  - CLI (`project.rs`, `mnemo.rs`, `import_cmd.rs`), hooks (`hook.rs`), MCP
    `roots/list` (`mcp.rs`, strictly read-only), and `policy.rs` resolve both
    `~/.mnemo/workspaces.json` bindings and `<workspace>/.mnemo.nosync/project.mnemo`
    while keeping `workspace_root` anchored to the project folder (preserving
    workspace-relative `.mnemoignore`, `protect.read_only` globs, canonical
    links, and `render`).
  - `mnemo inspect <external-brain>` performs reverse lookup in
    `~/.mnemo/workspaces.json` (and recognizes `.mnemo.nosync`) to resolve
    `workspace_root` for git ref-drift checks.
- **Workspace & brain management CLI (`REV-050.1`):**
  - `mnemo workspaces list [--json]`, `mnemo workspaces unbind [WORKSPACE]`,
    and `mnemo workspaces prune [--dry-run]` (never deleting `.mnemo` files).
  - `mnemo brain move <DEST>`: verifies no active main/sidecar/presence lock,
    relocates the `.mnemo` file (rename with cross-device copy+fsync fallback),
    cleans up the old `<old>.mnemo-shared/` sidecar directory, and updates
    `~/.mnemo/workspaces.json` atomically (OS Keychain unlocks automatically by
    internal brain salt).
  - `mnemo doctor` checks `~/.mnemo/workspaces.json` for stale bindings,
    symlinks, blocked keys, and dual-brain conflicts.

### Security

- **RB-011.2 symlink & loud split-brain guards (`REV-050.1`):**
  - Refuses symbolic links on `~/.mnemo`, `~/.mnemo/workspaces.json`,
    `.mnemo.nosync`, and target brain paths.
  - Blocks `$HOME` and filesystem roots (`/`, `C:\`) as workspace keys on both
    write and read.
  - Fails loudly naming both paths whenever a workspace root has both an
    in-workspace brain (`.git/mnemo/project.mnemo`, `.mnemo/project.mnemo`, or
    `.mnemo.nosync/project.mnemo`) and a `workspaces.json` binding, or both
    `.mnemo/project.mnemo` and `.mnemo.nosync/project.mnemo`.

### Docs & CI

- Polished `docs/integrations.md` Section 7 (T3 Code `--path-format=absolute`
  verification note and distinguishing T3-level pathless vs. agent-level CLI MCP
  entries) and added Section 11 covering dedicated local brain folders and
  cloud-synced workspaces (plus `mnemo/guide/guide.md` & `llms-full.txt`).
- Updated pinned GitHub Actions (`actions/upload-pages-artifact` v5.0.1 in
  `pages.yml`, `softprops/action-gh-release` v3.0.6 in `release.yml`) and
  configured `.github/dependabot.yml` to ignore major updates for
  `charmbracelet/vhs-action` (keeping `v2.1.1` for `demo.yml`).

## [0.31.3] - 2026-12-20

Priority patch security & profile-isolation release (`REV-049.1`) unblocking
multiplexed Hermes Agent gateways (`NousResearch/hermes-agent#172284`; file
format stays v9):

### Security & Fixed

- **Keychain-only secret resolution (`keys::resolve_keychain_only`) & Python
  `mnemo_engine.open(..., allow_env=False)` (`REV-049.1`):**
  - Factored `mnemo_engine::keys::resolve(...)` into an internal
    `resolve_inner(..., allow_env: bool)` and exported
    `mnemo_engine::keys::resolve_keychain_only(path, store)` (`allow_env=false`),
    guaranteeing zero `std::env::var` reads for `MNEMO_KEY`, `MNEMO_PASSPHRASE`,
    `MNEMO_KEY_FILE`, and `MNEMO_KEY_COMMAND` (and zero env-skip notes) while
    leaving `keys::resolve(...)` 100% unchanged for existing callers.
  - Added backward-compatible keyword-only `allow_env: bool = True` to Python
    `mnemo_engine.open(...)`; when `passphrase=None` and `allow_env=False`,
    probes only the OS key store via `resolve_keychain_only` and raises
    `ValueError` on `NoSource` with zero `UserWarning`s.
  - Updated Hermes Agent provider (`mnemo_engine.integrations.hermes`)
    `_open_brain_locked` step `(b)` to call
    `mnemo_engine.open(str(db_path), shared=True, allow_env=False)` so an
    existing profile brain without an explicit secret in `<hermes_home>/.env`
    can never fall back to process-wide `os.environ` keys in multiplexed
    gateways.
  - Re-pinned `integrations/hermes/plugin.yaml` to `version: "0.31.3"` and
    `mnemo-engine==0.31.3`.

## [0.31.2] - 2026-12-20

Patch release bundling live dogfooding ergonomics (non-git workspace support,
Antigravity `mnemo init` PTY safety, `--attach` & stdin `--from-json -` skill
guidance) and Node.js multi-agent read-scoping hardening (file format stays v9):

### Added

- **First-class non-git workspace support (`.mnemo/project.mnemo`, `REV-048.1`):**
  - Unified 3-tier project brain discovery across CLI (`project.rs`, `onboard.rs`,
    `hook.rs`, `import_cmd.rs`, `inspect.rs`, `mnemo.rs`), core (`policy.rs`),
    and MCP (`mcp.rs`):
    1. Git repositories continue using `<git-common-dir>/mnemo/project.mnemo`
       unchanged.
    2. Migrated repository safety: inside a git repository without a `.git/mnemo/`
       brain yet, adopts `<git-toplevel>/.mnemo/project.mnemo` (refusing symlinks)
       so running `git init` later never creates a second empty brain.
    3. Non-git folders walk up ancestor directories for regular file
       `.mnemo/project.mnemo`, stopping strictly before canonicalized `$HOME` and
       `/` (preventing collisions with `~/.mnemo/personal.mnemo` or stray home
       brains) and refusing symlinks on both `.mnemo` and `project.mnemo`.
  - Pathless `mnemo init` and `mnemo onboard` now work in non-git folders
    (creating `<cwd>/.mnemo/project.mnemo` with mode `0700` on Unix, skipping
    `.git/info/exclude` and git-log mining while preserving ADR/Markdown/Claude
    auto-memory absorb and `mnemo onboard --undo`), while refusing directly at
    `$HOME` or `/`.
  - `detect_workspace_root`, `.mnemoignore`, `mnemo link --role canonical`,
    `mnemo render`, `PreToolUse` `protect.read_only` guardrails, and MCP
    `roots/list` binding all resolve non-git workspace roots from root and
    subdirectories.
- **Antigravity & agent-shell `mnemo init` PTY safety (`REV-048.2`):**
  - Added `ANTIGRAVITY_AGENT` to `AGENT_MARKERS` in `mnemo/src/keys/display.rs`
    so recovery-code display refuses cleanly in Antigravity PTY subprocesses.
  - Added `--no-prompt` (aliases `--yes`, `-y`) to `mnemo init` to skip the
    interactive recovery-code prompt and print the standard `human step:`
    recovery-code backup instruction.
- **Single-brain vs. `--attach` and stdin `--from-json -` guidance (`REV-048.3`):**
  - Updated the top guide card in `mnemo/guide/guide.md` (feeding `onboard`
    editor rules, MCP instructions, and hooks) and regenerated `llms-full.txt`
    and plugin skill/guide files (`antigravity`, `claude-code`, `codex`, `gemini`)
    to recommend one workspace brain with `mnemo onboard --attach <alias>:<path>:ro`
    (or `--with-personal`) for read-only reference libraries, and
    `mnemo commit --from-json -` / MCP `commit_deltas` over plaintext JSON scratch
    files.

### Security & Fixed

- **Node.js `agents.js` & `vercel-ai.js` cross-agent read-scoping (`CWE-862`):**
  - Added fail-closed validation of `defaultAgentId` / `agentId` and
    `requireAgentScope` in `mnemoToolDefinitions` (`toOpenAIAgentsTools`,
    `toMastraTools`, `mnemoTools`) and `mnemoMiddleware`.
  - Propagated caller-configured `defaultAgentId` / `agentId` into `recall`
    (both `recallTextBudgeted` and `recallText`), `why`, and middleware
    `transformParams` plus per-agent LLM cache namespace isolation (strictly
    ignoring any model-supplied `agentId`).
  - Added agent ownership verification before `confirm` (resolving ULID via
    `db.get` or live key via agent-scoped `db.history`) and fail-closed refusal
    for brain-wide `brief` when agent-scoped mode is active.
  - Suppressed the brain-wide unconfirmed-fact count hint in Node
    `recallTextBudgeted` when `agentId` is set.

## [0.31.1] - 2026-12-19

Patch security & ecosystem-review release addressing Hermes Agent marketplace
review feedback (`NousResearch/hermes-agent#172284`) and OpenClaw ClawHub
ClawScan findings (with cross-plugin parity; file format stays v9):

### Security & Fixed

- **Hermes Agent profile-scoped environment resolution & honest storage disclosure
  (`mnemo_engine.integrations.hermes`, `integrations/hermes/plugin.yaml`,
  `docs/integrations.md`, `mnemo-python/README.md`):**
  - Replaced all scope-blind `os.environ.get(...)` reads (`passphrase_env` /
    `MNEMO_PASSPHRASE`, `MNEMO_KEY`, `MNEMO_HERMES_DB`, `HERMES_HOME`) with
    profile-scoped resolution: `<hermes_home>/.env` (via
    `hermes_cli.profile_env.load_env_file` or stdlib `.env` parser) followed by
    Hermes's scope-aware reader (`hermes_cli.config.get_env_value_prefer_dotenv`
    / `get_env_value`) and `hermes_constants.get_hermes_home()`. Fails closed
    under `agent.secret_scope` multiplexing and never falls back to process-wide
    `os.environ` when running inside Hermes, preventing cross-profile secret or
    path bleed.
  - Updated storage-path disclosures across `integrations/hermes/plugin.yaml`,
    `integrations/hermes/README.md`, `docs/integrations.md` (Section 9), and
    `mnemo-python/README.md` to clearly document both default storage under
    `$HERMES_HOME/emnemo/` and user-configured custom `db_path` /
    `MNEMO_HERMES_DB` locations (with optional `0o600` `.key` fallback beside
    that path, still refusing git checkouts by default unless
    `allow_git_keyfile` is enabled).
- **Cross-agent provenance isolation (`WhyOptions::agent_id`) & fail-closed
  `memory_why` / `emnemo_why`:**
  - Added `WhyOptions::agent_id` (`Option<String>`) and `.agent_id(...)` builder
    in Rust core (`mnemo/src/provenance.rs`, `mnemo/src/store/provenance.rs`),
    forwarded by `SharedMnemo::why` and `BrainSet::why`, enforcing strict
    per-agent scoping across direct ULID/key/ref/SHA-256 lookup, supersession
    history & `_mnemo.links` traversal, Stage-2 recall fallback, related tasks,
    related findings, and open essence questions.
  - Exposed optional `agentId` (Node `Mnemo.why` / `BrainSet.why`) and
    `agent_id` (Python `Mnemo.why` / `BrainSet.why`).
  - Wired `ctx.agentId` / `cfg.agentScope` into OpenClaw `memory_why` (failing
    closed on empty/invalid `ctx.agentId` or when `requireAgentScope: true` has
    no valid identity) and `agent_id` into Hermes `emnemo_why`.
- **Recall frame-label & key sanitization (`<emnemo-memories>`):**
  - Sanitized `hit.key`/`hit.id` and `hit.memoryType` in OpenClaw
    `formatFramedRecall` and Hermes `_format_framed_recall` (stripping
    `<emnemo-memories>` tags, control chars/newlines, and `<`, `>`, `[`, `]`)
    and sanitized/validated keys on write in `memory_store` and `emnemo_remember`
    so crafted keys cannot break out of `<emnemo-memories>`.

## [0.31.0] — 2026-12-16

"Drop-in Ecosystem Plugins: OpenClaw & Hermes Agent": ships zero-cloud-API-key,
single-file encrypted local memory plugins inside the existing `mnemo-engine`
npm and PyPI packages for both OpenClaw (`openclaw plugins install
npm:mnemo-engine`, `REV-041.4`, `REV-043.1`, `REV-043.3`) and Hermes Agent
(`pip install mnemo-engine`, `REV-041.4`, `REV-043.2`, `REV-043.3`), with
matching copy-paste recipes across `docs/integrations.md`, Node/Python READMEs,
the embedded guide, and `llms.txt` (format stays v9; zero new core crates or
runtime dependencies).

### Added

- **Drop-in OpenClaw memory plugin (`openclaw plugins install npm:mnemo-engine`,
  `openclaw.plugin.json`, `mnemo-engine/openclaw`, `v0310-1`, `REV-041.4`,
  `REV-043.1`, `REV-043.3`):**
  - Bundled `openclaw.plugin.json` (`id: "emnemo"`, `kind: "memory"`, JSON
    Schema `configSchema` with `additionalProperties: false`, `uiHints`, and
    `toolMetadata`) and `openclaw.extensions` (`./openclaw.mjs`) inside the
    existing `mnemo-engine` npm package, plus dual ESM/CJS `mnemo-engine/openclaw`
    subpath exports (`openclaw.js`, `openclaw.mjs`, `openclaw.d.ts`,
    `openclaw.d.mts`).
  - Registered `memory_recall`, `memory_store`, `memory_forget`, and
    `memory_why`, `before_prompt_build` bounded `<emnemo-memories>` recall
    framed strictly as untrusted historical data, `agent_end` encrypted thread
    archiving and bounded deterministic `[Hypothesis]` capture (with secret
    redaction, prompt-injection filtering, and incognito-session skip), and
    `providerRuntime` authority isolation (`operator`, `owner-private`
    same-agent enforcement, and `host` denial).
  - Opens `~/.openclaw/memory/emnemo.mnemo` in shared mode (`Mnemo.openShared`)
    for concurrent `mnemo inspect` / `mnemo render --wiki` access, with
    `MNEMO_PASSPHRASE` / `MNEMO_KEY` -> OS Keychain -> atomic `0o600`
    `emnemo.key` fallback (refusing `.git` checkouts by default unless
    `allowGitKeyfile`).
- **Drop-in Hermes Agent `MemoryProvider` plugin (`pip install mnemo-engine`,
  `hermes_agent.memory_providers`, `mnemo_engine.integrations.hermes`,
  `integrations/hermes/__init__.py`, `v0310-2`, `REV-041.4`, `REV-043.2`,
  `REV-043.3`):**
  - Registered `emnemo = "mnemo_engine.integrations.hermes"` under
    `[project.entry-points."hermes_agent.memory_providers"]` in
    `mnemo-python/pyproject.toml` for zero-copy auto-discovery in default
    `in_process` mode (`memory.provider: emnemo` in `~/.hermes/config.yaml`),
    plus the 11-line host-isolation shim at `integrations/hermes/__init__.py`
    for `plugins.isolation: host`.
  - Implemented `MnemoMemoryProvider` with strictly instance-scoped state and
    per-instance `threading.RLock` bound to `hermes_home` (safe concurrent
    profile multiplexing), non-primary (`agent_context != "primary"`) write
    suppression, `emnemo_recall`/`emnemo_remember`/`emnemo_why`/`emnemo_forget`
    raw OpenAI tool schemas, `prefetch`/`queue_prefetch`/`sync_turn`/
    `on_pre_compress`/`on_session_end`/`shutdown` lifecycle hooks,
    `get_config_schema`/`save_config` (`hermes memory setup`), shared-mode
    opening (`shared=True`), secret redaction, prompt-injection filtering, and
    atomic profile-scoped `0o600` `.key` fallback.
- **OpenClaw & Hermes Agent setup recipes (`v0310-3`, `REV-041.4`,
  `REV-043.1..3`):**
  - Added Sections 8 (OpenClaw) and 9 (Hermes Agent) plus a top-level
    integration table to `docs/integrations.md` (renumbering Obsidian & GitHub
    Markdown Wiki Mirror to Section 10).
  - Updated `mnemo/bindings/node/README.md`, `mnemo-python/README.md`,
    `mnemo/guide/guide.md`, `mnemo/src/guide.rs`, `llms.txt` (`<= 30` lines),
    and `llms-full.txt`.

## [0.30.0] — 2026-12-15

"Zero-Homework Day-1 Auto-Bootstrap, Deterministic Negative Memory & Obsidian
Wiki Mirror": turns fresh `mnemo onboard` runs into immediate Day-1 value from
local git history, repo ADRs, and worktree-aware Claude auto-memory
(`mnemo import --from git`, `mnemo absorb`, `REV-041.2` + `REV-042.1`), adds
deterministic zero-API-key `dead_end.*` and `lesson.*` auto-staging inside
existing lifecycle hooks with strict false-positive and TDD-safety guards
(`REV-041.3` Part 1 + `REV-042.2`), and adds an Obsidian- and GitHub-native
5-file Markdown wiki mirror (`mnemo render --wiki <DIR>`, Python `render_wiki`,
Node.js `renderWiki`, `REV-041.3` Part 2 + `REV-042.3`) (format stays v9; zero
new core crates).

### Added

- **Zero-homework Day-1 auto-bootstrap (`mnemo import --from git`, `mnemo absorb`,
  `mnemo onboard --bootstrap` / `--no-bootstrap`, `v0300-1`, `REV-041.2`,
  `REV-042.1`):**
  - Added pure-local `mnemo import --from git` (`--limit` default 200,
    `--since-days` default 90, `--max-items` default 35, `--dry-run`,
    `--json`/`--format`) mining git reverts (`dead_end.git.<short-sha>`,
    `Episodic`) and high-signal rationale commits (`decision.git.<short-sha>`,
    `Semantic`) with unborn-HEAD safety, shallow-clone note, noisy/merge/bump
    skipping, `>20`-file/bulk-rename ref-spam suppression, existing-`HEAD`-file
    ref filtering, strict `redact::secrets` + `PrivacyPolicy` + `.mnemoignore`
    enforcement, zero-waste cold path, single batch embed + single WAL flush,
    idempotency, confirmation preservation, and strict `Epistemic::Hypothesis`
    staging.
  - Added top-level `mnemo absorb` (under `Knowledge & Provenance` in
    `mnemo --help`) combining local git history, auto-discovered repo ADRs
    (`docs/adr/`, `ADR/`, `DECISIONS.md`), and worktree-aware Claude Code
    auto-memory (`<root>` and `<git-common-dir>/..`), with
    `--no-git`/`--no-docs`/`--no-claude` selectors.
  - Integrated Day-1 bootstrap by default on fresh `mnemo onboard` brains
    (`--no-bootstrap` opt-out, `--bootstrap` on existing brains, TTY dry-run
    preview counts, graceful 1-line `--no-model` skip, and plain-text
    `Try it now: mnemo why <most-referenced-existing-file>` proof output
    strictly restricted to files existing at `HEAD`).
- **Deterministic zero-API-key negative memory & user-correction auto-staging
  (`auto_stage.rs`, `hook.rs`, `onboard.rs`, `v0300-2`, `REV-041.3`,
  `REV-042.2`):**
  - Default-on hook auto-staging with zero new `PostToolUse` hook processes,
    opt-out via `MNEMO_AUTO_STAGE=off` (`0`/`false`/`no`) or
    `mnemo onboard --no-auto-stage` (persisted across bare re-runs; re-enabled
    via `--auto-stage`), and a hard per-session cap of 5 distinct normalized
    slugs (repeats never burn the cap; confirmed `[Fact]` records are never
    demoted).
  - Placed `<0.2ms` pure-string `lesson.<slug>` detection in
    `user_prompt_inner` (`UserPromptSubmit` / `PreInvocation`, skipping Cursor
    `postToolUse`) with strict false-positive guards (USER turns only,
    prompt/line start, `15..=240` chars, rejecting blockquotes, lists, `>3`-line
    pastes, code fences, stack traces, URLs, `?`, conditional/interrogative
    prefaces, and pronoun-only targets) and cached-only embedding on matches
    (never downloading a model).
  - Placed TDD-safe `dead_end.<slug>` detection (`git revert`,
    `git checkout -- <file>`, `git restore <file>`, or `>= 3` consecutive
    failing edit/test/build cycles with no subsequent passing run in the
    session — normal `red -> red -> red -> green` loops stage zero dead ends)
    plus missed `lesson.*` scanning in `save_transcript` (`PreCompact`,
    `SessionEnd`, Devin `PostCompaction`, Antigravity `Stop`) on ONLY the newly
    ingested turn slice for 100% solo-user coverage without `MNEMO_AGENT`.
  - Immediately refreshes `GUARDRAIL_REFS_NOTE` with the post-flush file stamp
    and clears per-file session dedupe markers so the very next `PreToolUse`
    surfaces `[HEADS-UP]`.
- **Obsidian- & GitHub-compatible Markdown wiki mirror (`mnemo render --wiki
  <DIR>`, `mnemo_engine::render_wiki`, Python `render_wiki`, Node.js
  `renderWiki`, `v0300-3`, `REV-041.3`, `REV-042.3`):**
  - Added pure deterministic `mnemo_engine::render_wiki` projecting 5 owned
    Markdown files (`index.md`, `decisions.md`, `dead-ends.md`, `invariants.md`,
    `hypotheses.md`) with relative Markdown links (never bare `[[wikilinks]]`),
    timestamp-free YAML frontmatter for 0-line `git diff`s, crisp partitioning
    (`decisions.md` excludes `dead_end.*`/`lesson.*`; `hypotheses.md` lists all
    live hypotheses with ready-to-run `mnemo confirm <key>` commands), strict
    `VisibilitySet::DEFAULT` (omits `private` records and unverified `SECURITY`
    findings), and `sanitize_for_share` + active `PrivacyPolicy` redaction.
  - Added `mnemo render [PATH] --wiki <DIR>` with strict CLI flag exclusivity
    (rejects `--prefix`, `--pinned`, `--scope`, `--columns`, `--format csv`,
    and `--out`), hardened directory/symlink/workspace-escape/`.mnemoignore`/
    `protect.read_only` checks, atomic writes skipping unchanged files so
    Obsidian watchers stay quiet, and strict preservation of sibling human
    notes and `.obsidian/`.
  - Exposed programmatic `db.render_wiki()` in Python (`mnemo-engine`) and
    `await db.renderWiki()` in Node.js (`mnemo-engine`).

## [0.29.2] — 2026-12-15

"T3 Code Cross-Worktree Memory, Unified `emnemo` Branding & Clean 5-Command
CLI Help": adds first-class T3 Code MCP onboarding (`mnemo onboard --client
t3code` / `mnemo mcp install --client t3code`) and a cross-worktree shared
brain recipe in `docs/integrations.md` (`REV-040.1`, `REV-040.2`), unifies all
user-facing product copy under `emnemo` while keeping package/CLI/file
identifiers unchanged (`decision.brand-emnemo`, `REV-041.1`), overhauls
`mnemo --help` around the 5 everyday commands with zero leaked internal
roadmap/phase/review tags (`REV-041.1`), and widens `release.yml`'s npm OIDC
async-processing verification polling to `24 x 15s` (6 min) for both platform
subpackages and root `mnemo-engine` (format stays v9; zero new crates).

### Added

- **First-class T3 Code MCP target (`onboard.rs`, `mcp_install.rs`, `v0292-1`,
  `REV-040.1`):**
  - Added `Target::T3Code` and `Client::T3Code` (clap primary name `t3code`,
    aliases `t3`, `t3-code`; MCP-only, user scope only) writing canonical T3
    `McpServerConfig` (`enabled: true`, `transport: {type: "stdio", command,
    args, env: []}`) to `${T3CODE_HOME:-~/.t3}/userdata/settings.json` under
    `mcpServers.mnemo`.
  - Strict auto-detection in `mnemo onboard`: detects T3 Code only when
    `<t3-home>/userdata` already exists (never creates `~/.t3` implicitly
    unless `--client t3code|t3|t3-code` is explicitly passed).
  - Enforced the pathless environment-wide invariant (`["serve", "--mcp",
    "--shared"]` + optional `--attach`; never `-C <repo>` or a repo `.mnemo`
    path), canonical + flat entry detection/idempotency/secret masking,
    malformed-JSON refusal, lossless `--undo` (removes only `mcpServers.mnemo`,
    never deletes `settings.json`, preserves `projectSettingsOverrides` and
    other servers verbatim), and hot-reload guidance in TTY & non-TTY output.
- **T3 Code cross-worktree shared brain recipe (`docs/integrations.md`,
  `mnemo/guide/guide.md`, `llms.txt`, `v0292-1`/`v0292-2`, `REV-040.2`):**
  - Added Section 7 ("T3 Code (Cross-Worktree Shared Brain)") covering
    one-command setup, manual pathless `settings.json` snippet, why
    `<git-common-dir>/mnemo/project.mnemo` shares decisions and coordination
    across linked worktrees and provider handoffs, and both T3 caveats
    (duplicate server toggle + fresh worktree lifecycle hooks).
- **CLI `--help` hygiene regression test (`mnemo/src/bin/mnemo.rs`, `v0292-2`,
  `REV-041.1`):**
  - Added `cli_help_tests::help_leads_with_five_everyday_commands_and_leaks_zero_internal_tags`
    recursively asserting that `mnemo --help` and every subcommand/nested
    subcommand `--help` surface leak zero internal roadmap/phase/review tags
    and that every registered subcommand appears in the grouped overview.

### Changed

- **Unified `emnemo` brand copy (`v0292-2`, `REV-041.1`,
  `decision.brand-emnemo`):**
  - Unified all Worker-owned user-facing copy to `emnemo` (`server.json` title,
    `mnemo/README.md`, `mnemo-python/README.md`, `mnemo/bindings/{node,swift,kotlin}/README.md`,
    `docs/integrations.md`, `docs/benchmarks.md`, `docs/brand.md`,
    `mnemo/guide/guide.md`, `mnemo/src/guide.rs`, `llms.txt`, `llms-full.txt`,
    `.claude-plugin/marketplace.json`, `integrations/` manifests/skills, and
    CLI/MCP user-facing messages) while keeping technical identifiers
    (`mnemo-engine`, `mnemo_engine`, `mnemo`, `.mnemo`, `_mnemo.*`, `MNEMO_*`,
    `Mnemo-Ref:`, `io.github.toarchkumar/mnemo`) unchanged.
- **5-command grouped `mnemo --help` overhaul (`mnemo/src/bin/mnemo.rs`,
  `hook.rs`, `mcp_install.rs`, `onboard.rs`, `v0292-2`, `REV-041.1`):**
  - Grouped top-level `mnemo --help` around **Start here (5 everyday
    commands)** (`onboard`, `recall`, `remember`, `why`, `inspect`) followed by
    `Knowledge & Provenance`, `Multi-Agent Coordination`, and `Storage, Sync &
    Crypto`, and stripped all leaked internal phase, milestone, gate, decision,
    spec, and review IDs from user-facing clap doc-comments with zero breaking
    CLI or flag changes.
- **Release workflow npm OIDC verification polling (`.github/workflows/release.yml`,
  `v0292-2`):**
  - Widened `publish-npm` registry availability checks from `6 x 10s` (60 s) to
    `24 x 15s` (6 min, `timeout-minutes: 15`) with progress logging for both
    the 5 `@emnemo/mnemo-engine-*` platform subpackages and root `mnemo-engine`
    so async OIDC `--provenance` indexing passes on attempt 1.

## [0.29.1] — 2026-12-14

"Unified Onboarding Parity & Instant First-Session Value": brings non-TTY
agent `mnemo onboard --yes` output into full parity with TTY human runs
(wired-editor restart step + scoped Claude Code / Cursor workspace-trust
guidance), adds passive zero-mutation first-60s value hints on freshly created
project brains (Claude auto-memory count, existing-repo Markdown import /
decision seeding, or new-project intent & stack decision), adds a concise
`Quick onboard` block to `llms.txt`, updates `guide.md` (Gemini CLI MCP-only
accuracy + `First 60 seconds` subsection), and exercises automated zero-secret
npm OIDC Trusted Publishing (`.github/release-npm = true`;
`.github/release-mobile` stays `false`; format stays v9; zero new crates).

### Changed

- **Unified human & agent onboarding parity (`onboard.rs`, `v0291-1`):**
  - Shared `changed_clients` and `restart_step` helpers between TTY
    `summary_tty()` and non-TTY agent `summary()` so non-TTY runs emit
    `human step: Restart <editors> (or start a new session) so it loads/they
    load the changes.` whenever editor configs were written.
  - Scoped the non-TTY workspace-trust `human step:` via `trust_step()` so
    Claude Code and/or Cursor are mentioned only when actually wired (and
    omitted completely when neither was wired, matching TTY mode).
- **Passive first-60s value hints on freshly created brains (`onboard.rs`,
  `import_cmd.rs`, `v0291-1`):**
  - Emitted identically in TTY (`Next:`) and non-TTY (`next step:`, plain text
    without Markdown backticks) **only** when `Item::CreateBrain` newly creates
    the project brain (bare re-runs over an existing brain and `--undo` stay
    quiet):
    1. Detects non-symlink `*.md` notes in `~/.claude/projects/<encoded>/memory`
       (`<1ms` read-only metadata) and suggests
       `mnemo import --from claude-memory --dry-run`.
    2. Otherwise detects existing repo docs (`CLAUDE.md`, `AGENTS.md`,
       `README.md`, or `docs/`) and suggests `mnemo import --from markdown
       <path> --dry-run` or seeding 3–5 confirmed `decision.*` facts + project
       `intent` essence.
    3. Otherwise (brand-new repo) suggests recording project `intent` essence
       and `decision.stack` so Session 1 recall is immediately useful.
- **`llms.txt` Quick Onboard & `guide.md` accuracy (`guide.rs`, `guide.md`,
  `llms.txt`, `llms-full.txt`, `v0291-1`):**
  - Added a 3-step `**Quick onboard (any git repo):**` block near the top of
    `llms.txt` while keeping it compact (`<= 40` lines, `<= 2,500` bytes).
  - Fixed `guide.md` Gemini CLI description to accurately reflect MCP-only
    (`.gemini/settings.json`) plus workspace context (`.gemini/GEMINI.md`), and
    added a `### First 60 seconds (new vs existing project)` subsection.
- **Automated npm OIDC Trusted Publishing (`npm-live-1`, PR #273):**
  - `.github/release-npm` is now `true`, enabling automated zero-secret OIDC
    publishing of `mnemo-engine` and all 5 `@emnemo/mnemo-engine-*` native
    packages on release tags.
- **Automated secretless MCP Registry publishing (`v0291-3r`, `REV-039.1`):**
  - Added `publish-mcp-registry` to `.github/workflows/release.yml` using
    least-privilege `github-oidc` (`id-token: write`, `contents: read`, zero
    secrets) and SHA-256-pinned `mcp-publisher` v1.8.7 after `attach`, so the
    official MCP Registry stays in lockstep on every tag release.

## [0.29.0] — 2026-12-14

"Small-Model Foraging & Hook Efficiency": bounded preceding-turn context on
`thread_search` (`--context <0..=3>` / `context_turns`) across Rust, CLI, MCP,
Python, and Node.js, unmistakable historical-only framing for superseded facts
in `why` and `brief`, pure zero-IO stale-ref classification for finding IDs
and brain keys, precision-first per-turn hook noise reduction (closed-allowlist
trivial-ack skip and session-start-anchored `MNEMO_RECENT_FACT_WINDOW_SECS`
auto-recall suppression), and a fair all-baselines Track C longitudinal
retrieval & stale-leak benchmark (`benchmarks/track_c.py`). Strictly
non-relational, zero new core/mobile dependencies, and no file format or
encryption change — stays v9. The Swift and Android packages stay at 0.20.0
(`.github/release-mobile` is `false`), and npm remains gated on
`.github/release-npm = false`.

### Added

- **Bounded `thread_search` preceding-turn context, explicit superseded framing,
  and pure `local_repo_file_ref()` stale-ref hygiene**
  (`v0290-1`, PR #268, `REV-037.1`, `REV-038.1`, `fact.local-repo-file-ref-task-ids`):
  - Added optional `context_turns` (`0..=3`, default `0`; values `> 3` return
    `InvalidArgument`) to `ThreadSearchRequest`, CLI
    `mnemo thread search --context <N>`, MCP `thread_search`, Python
    `Mnemo.thread_search(..., context_turns=0)`, and Node.js
    `db.threadSearch(query, { contextTurns })` (`index.d.ts`
    `ThreadSearchOptions.contextTurns` and `ThreadSearchHit.precedingContext`).
  - Each preceding-turn snippet is filtered to the same thread, excludes
    marker-only turns, respects active visibility and expiry, passes through
    `redact::sanitize_for_share` plus active `policy.privacy` text redaction,
    is UTF-8-safely capped at `<= 200` bytes, and is budgeted inside
    `max_bytes` strictly after primary hits (always preserving primary matches).
    `preceding_context` uses `skip_serializing_if = "Vec::is_empty"`, keeping
    `context=0` JSON output byte-identical to v0.28.0.
  - Updated `WhyReport::render_text` / `render_mcp` and
    `BriefReport::render_markdown` / `render_mcp` to label superseded entries
    as `[Superseded -- historical only, not current]` under
    `"History (Superseded / Stale -- historical only, do not use as current):"`
    so small local models do not act on superseded facts as current state
    (`EpistemicState::label() == "superseded"` in JSON and compact
    `inspect`/`render` badges are unchanged).
  - Hardened stale-ref path detection with pure zero-IO
    `local_repo_file_ref()`: accepts `file:` prefixes, paths containing `/` or
    `\`, known extensionless root files (`Dockerfile`, `Makefile`, `Justfile`,
    etc.), dotfiles (`.gitignore`, `.mnemoignore`, `.env`, etc.), and recognized
    file extensions including `:line` suffixes (`Cargo.toml:12`,
    `Dockerfile:10`), while ignoring digit-only finding suffixes (`RB-026.1`,
    `REV-034.1`), bare hyphenated task slugs (`v0260-6`, `rev-038`), and
    brain-key namespaces (`spec.*`, `decision.*`, `status.*`, `report.*`,
    `fact.*`, `policy.*`).
- **Per-turn hook efficiency & fair all-baselines Track C longitudinal
  benchmark** (`v0290-2`, PR #269, `REV-037.2`, `REV-038.2`):
  - Added strict closed-allowlist `is_trivial_ack` (37 phrases; zero word-count
    heuristics) to `hook.rs` so trivial confirmations (`ok`, `thanks`, `lgtm`,
    `sounds good`, etc.) suppress **only** attached auto-recall while never
    suppressing unread coordination notices, edit guardrails, or consolidation
    nudges, and preserving the Antigravity `{}` empty-hook contract.
  - Added session-start-anchored recent-fact suppression in `hook.rs` via
    `hook.session-start.<hash>` sidecar timestamps and
    `MNEMO_RECENT_FACT_WINDOW_SECS` (default `300`, `0` disables): facts
    written during the active session within the configured window are omitted
    from per-turn auto-recall (already in live context), while pre-session
    handover facts written before the session started are never suppressed.
  - Added Track C longitudinal benchmark (`benchmarks/track_c.py`, wired into
    `benchmarks/run.py --track c`, `--smoke`, and `--full`) evaluating 4 age
    buckets (`0-3m`, `3-12m`, `1-2y`, `2y+`) across `single_value` and
    `competing_value` queries over all 6 local baselines (including the SQLite
    FTS5 + cosine RRF steelman) with explicit documentation that it measures
    zero-API-key retrieval delivery and stale-fact leak rate rather than LLM
    reader QA.
  - Synced `mnemo/src/guide.md` and `llms-full.txt` with all v0.29.0
    foraging and hook controls.

## [0.28.0] — 2026-12-13

"Hardened State & Privacy Boundaries": atomic multi-key provenance commits
(`mnemo commit`, upgraded `commit_deltas` with strict `event_id` replay
idempotency vs conflict refusal, coupled-key lineage, and `--dry-run`),
zero-preamble onboarding DX (`mnemo onboard --no-start-hook` / `--start-hook`
and `<1ms` zero-open `--hook-budget 0`, plus a concise complement-not-replace
`llms.txt`), enforceable inside-brain privacy policies (`policy.privacy` with
store-level `policy.*` tamper guard, precision-first pure-Rust PII/secret
detection with zero core `regex` crate, root-only `.mnemoignore` with symlink
and `..` containment, and opt-in hard-deny `protect.read_only` `PreToolUse`
hooks across all 5 editors), zero-omission pinned invariants (`--pin` /
`--pin-scope`, `mnemo pinned`, `boot` reserved band + loud `[PINNED OVERFLOW]`
banner, `doctor` bloat check), canonical external file links (`mnemo link`,
stat-only `<1ms` `boot`, `<=50 MiB` 64 KiB stream-hash in `stale`/`doctor`),
template-free deterministic `mnemo render` (Markdown/CSV with unconditional
OWASP CSV formula-injection neutralization and atomic `--out`), and full
Python, Node.js, and guide parity. Strictly non-relational (zero SQL, schemas,
joins, or template DSL), zero new core/mobile dependencies, and no file format
or encryption change — stays v9. The Swift and Android packages stay at 0.20.0
(`.github/release-mobile` is `false`), and npm remains gated on
`.github/release-npm = false`.

### Added

- **Atomic provenance commits & zero-preamble onboarding DX**
  (`v0280-1`, PR #262, `REV-034.1`, `REV-035.1`, `REV-036.1`):
  - Upgraded `Mnemo::commit_deltas`, MCP `commit_deltas`, and added CLI
    `mnemo commit --from-json <file|->` (`--event-id`, `--message`,
    `--dry-run`, `--format text|json`) for atomic single-fsync multi-key
    commits carrying full v0.26.0/v0.28.0 provenance (`refs`, `links`,
    `epistemic`, `source_thread`, `source_turns`, `visibility`, `as_of`,
    `review_by`, `ttl_secs`/`expires`, `pinned`, `pin_scope`, `confirm`,
    `confirmed_by`, `confirmed_via`; `memory_type` defaults to `semantic`).
  - Added upfront atomic validation (rejecting empty/duplicate keys and
    conflicting `epistemic="hypothesis"` + `confirm=true` before any write),
    strict `event_id` replay idempotency via canonical SHA-256 payload digest
    (`already_applied: true` on exact replay with zero duplicate writes;
    hard conflict refusal on mismatched payload under the same `event_id`),
    `dry_run: true` zero-write preview, and coupled-key lineage (`event_id`,
    `commit_message`, visibility-scoped sibling keys) in `mnemo history` and
    `mnemo why`.
  - Added `mnemo onboard --no-start-hook` / `--start-hook` across all 5 hook
    editors (omitting `SessionStart` injection while preserving MCP, passive
    capture, and edit guardrails, persisted across bare re-runs and removed
    cleanly on `--undo`), and `<1ms` zero-open short-circuit for
    `--hook-budget 0` (emitting `{}` on Antigravity without opening the
    keychain or brain file).
  - Refreshed `llms.txt` (`<= 45` lines, `< 2.5 KB`, `llmstxt.org`-valid)
    around the complement-not-replace 3-bucket boundary (`CLAUDE.md`/`SKILL.md`
    for static rules, git Markdown for canonical specs, `.mnemo` for living
    recall, lineage, and coordination).
- **Enforceable inside-brain privacy policy, pure-Rust PII/secret detection,
  `.mnemoignore`, and `protect.read_only` guardrails**
  (`v0280-2`, PR #263, `REV-034.2`, `REV-036.2`):
  - Added inside-brain privacy policy records (`_mnemo.kind = "policy"`, key
    `policy.privacy`) with store-level tamper guard blocking normal
    `remember`/`update`/`delete`/`commit_deltas` writes to `policy.*`,
    CLI `mnemo policy show|set|add|remove|check|reset` (built-in presets
    `secrets-only`, `personal-finance`, `strict`; non-interactive
    strengthening; interactive TTY confirmation required for any weakening
    with zero `--yes`/`--force`/env bypass), strictly read-only MCP `policy`
    tool, `BrainSet` `:rw` union-strictest enforcement, fail-closed sync/merge
    conflict union, and `mnemo doctor` `"policy"` audit.
  - Added precision-first pure-Rust PII and custom-pattern detectors (zero
    new `regex` crate in core/mobile): SSA-rule SSN, context-gated EIN and
    ABA routing checksum, IIN+Luhn credit card numbers, 8 developer secret
    shapes, and bounded custom literal/glob patterns (`<= 32` patterns,
    `<= 256` bytes each), supporting `off`, `redact`, and non-echoing `reject`
    modes (naming matched classes only, never echoing secrets or PII).
  - Added root-only `.mnemoignore` combined with inside-brain `policy.ignore`
    (non-weakening `!negation`, symlink and `..` traversal containment) across
    `--ref` paths, hooks, imports, links, and `render --out`.
  - Added opt-in hard-deny `policy.protect_read_only` enforcement in
    `PreToolUse` across all 5 hook editors (Claude Code, Cursor, Codex,
    Devin/Windsurf, and Antigravity `PreToolUse`).
- **Zero-omission pinned invariants, canonical external links, template-free
  `mnemo render`, and Python/Node/guide parity**
  (`v0280-3`, PR #264, `REV-034.3`, `REV-034.4`, `REV-036.3`):
  - Added zero-omission pinned invariants (`--pin` / `--no-pin` / `--pin-scope`
    on `remember`/`update`, `mnemo unpin`, `mnemo pinned [--scope] [--budget]
    [--unlimited] [--format text|json]`, read-only MCP `pinned` tool):
    deterministic `(pin_scope, key, id)` ordering, `VisibilitySet::DEFAULT`,
    never ranked out by similarity and never silently truncated (loud
    `MnemoError::PinnedOverflow` naming scope, needed bytes, and budget),
    top-priority `boot` band (up to 50% of boot budget verbatim or loud
    `[PINNED OVERFLOW]` banner with per-scope commands without crashing), and
    `mnemo doctor` `"pinned"` bloat checks (`>4 KiB` warn, `>8 KiB` issue).
  - Added canonical external file links (`mnemo link <path> --role canonical
    [--scope] [--note]`, `mnemo link list`, `mnemo link remove`, read-only
    stat-only MCP `links` tool): stored as `_mnemo.kind = "canonical_link"`
    (excluded from recall, ANN/BM25, reembed, and `export --git`), refusing
    `.mnemoignore`, `policy.ignore`, symlinks, and `..` escapes; strictly
    stat-only `<1ms` checks in `boot` (`[canonical | ok]`, `[canonical |
    changed (stat)]`, `[canonical | MISSING]`) and 64 KiB streaming SHA-256
    verification in `mnemo stale` and `mnemo doctor` only when `(size, mtime)`
    changed and file size is `<= 50 MiB` (`> 50 MiB` reports
    `stat-checked (>50 MiB)` cleanly; SQLite WAL sidecar caveat documented).
  - Added template-free `mnemo render` (`--prefix <p>` or `--pinned [--scope]`,
    `--columns key,epistemic,content,refs,updated_at`, `--format markdown|csv`,
    optional atomic `--out <path>`): deterministic sort, `VisibilitySet::DEFAULT`,
    `redact::sanitize_for_share` on every emitted cell, unconditional OWASP
    CSV formula-injection neutralization (`=`, `+`, `-`, `@`, `\t`, `\r` raw
    or trimmed prefixed with `'` inside RFC-4180 quotes), safe Markdown table
    escaping, and atomic `--out` write refusing `.mnemoignore`, `policy.ignore`,
    `policy.protect_read_only`, symlinks, and `..` escapes.
  - Added full Python (`mnemo-python`) and Node.js (`mnemo/bindings/node`,
    strict `index.d.ts`, `JS_EMBEDDER_GATED_MNEMO_METHODS`) parity for
    `commit_deltas`/`commitDeltas`, `pinned`, strictly read-only `policy`, and
    `pinned`/`pin_scope` write options, plus final `mnemo/guide/guide.md`,
    `llms.txt`, and `llms-full.txt` sync.

## [0.27.0] — 2026-12-13

"Node.js / TypeScript & Official Agent Framework Integrations": production
**NAPI-RS v3** Node.js/TypeScript package (`mnemo-engine`, N-API `>= 8`,
`Node >= 20 LTS` / Bun / Deno) with async-first libuv `AsyncTask` (zero Tokio
bloat), `Arc<Mutex>` `Promise.all` concurrency safety, `Float32Array` vectors,
54+ methods with full v0.26.0 parity (`Mnemo`, `BrainSet`, Decision Provenance
`confirm`/`why`/`brief`, threads, essence, result cache, 19 typed error
classes, `Symbol.asyncDispose`/`Symbol.dispose`), dual ESM/CJS with zero
dual-package hazard, strict `.d.ts`/`.d.mts` declarations, and a 5-target
`glibc <= 2.35` npm packaging & OIDC Trusted Publishing pipeline (gated on
`.github/release-npm = false` pending the 1-time 6-package `@emnemo` npm org
OIDC bootstrap); plus zero-bloat official agent framework integrations across
TypeScript (`mnemo-engine/vercel-ai`, `mnemo-engine/langgraph`,
`mnemo-engine/agents`) and Python (`mnemo_engine.integrations.langgraph`,
`mnemo_engine.integrations.tools`) with zero mandatory framework runtime
dependencies, full Python v0.26.0 Decision Provenance parity (`confirm`,
`why`, `brief`), and copy-paste recipes in `docs/integrations.md` (including
Claude Agent SDK via native `mnemo serve --mcp`). No file format or encryption
change — stays v9. The Swift and Android packages aren't published in this
release: they stay at 0.20.0 (`.github/release-mobile` is `false`).

### Added

- **Production Node.js / TypeScript package (`mnemo-engine`, NAPI-RS v3)**
  (`v0270-1`, `REV-033.1`, `REV-033.2`):
  - Upgraded `mnemo/bindings/node/` to NAPI-RS v3 (`napi 3.17.0` with `napi8`,
    `dyn-symbols`, `serde-json`, **zero `tokio` dependency**; `napi-derive
    3.8.0`; `napi-build 2.7.0`) with `keychain` and `embed-candle` features
    enabled by default (matching PyPI wheels).
  - Async-first Promise API executed on libuv's thread pool via `napi::Task` +
    `AsyncTask` across 54+ methods covering full v0.26.0 parity (`Mnemo`,
    `BrainSet`, Decision Provenance `confirm`/`why`/`brief` with
    `VisibilitySet::DEFAULT` and secret/home-path redaction, threads, essence,
    exact & semantic result cache, snapshots/PITR, compact, verify,
    built-in Candle embedder, and custom async JS `setEmbedder` callbacks via
    leak-free `ThreadsafeFunction`), plus `*Sync` escape hatches (`openSync`,
    `getSync`, `recallSync`, `cacheGetSync`) and `Float32Array | number[]`
    vector inputs.
  - Concurrency & safety: `Arc<Mutex<Option<...>>>` serialization for
    concurrent `Promise.all` calls, idempotent `close()` +
    `Symbol.asyncDispose` / `Symbol.dispose`, zeroized passphrases never echoed
    in JS `Error` messages, and 19 typed error subclasses of `MnemoError`.
  - Dual ESM (`index.mjs`) + CommonJS (`index.js`) entrypoints with strict
    `.d.ts` / `.d.mts` declarations, zero dual-package hazard, platform loader
    resolving `@emnemo/mnemo-engine-<target>`, actionable unsupported/Alpine
    musl error messages, and 3-OS Node 20/22 CI (`ubuntu-22.04`,
    `macos-latest`, `windows-latest`) with strict `tsc --noEmit --strict`.
- **Zero-bloat Official Agent Framework Integrations (3 TS + 2 Python)**
  (`v0270-2`, `REV-033.3`):
  - Zero mandatory framework runtime dependencies in both
    `mnemo/bindings/node/package.json` (all `peerDependencies` optional) and
    `mnemo-python/pyproject.toml`.
  - **`mnemo-engine/vercel-ai`** (Vercel AI SDK v5/v6): `mnemoTools(db, opts?)`
    exposing `recall`, `remember`, `why`, `brief`, `confirm` using pure JSON
    Schema `inputSchema` (zero legacy `parameters`, zero Zod dependency,
    optional `schemaFactory: jsonSchema` hook) and `mnemoMiddleware(db, opts?)`
    (`specificationVersion: 'v2' | 'v3'`, data-framed `transformParams` recall
    injection without mutating caller params, and `wrapGenerate` encrypted
    result caching).
  - **`mnemo-engine/langgraph`** (LangGraph.js `BaseStore`): `MnemoStore`
    implementing `get`, `put`, `delete`, `search` (`query`, `$eq/$ne/$gt/$gte/$lt/$lte/$in`
    filters, `limit`, `offset`), `listNamespaces`, and `batch` over
    deterministic percent-escaped keyed records (`lg:<segments>::<key>`) with
    strict segment-boundary namespace isolation (`['user_1']` never matches
    `['user_10']`), plus `Mnemo.memories()` for stateless persistence across
    reopen.
  - **`mnemo-engine/agents`**: canonical `mnemoToolDefinitions(db, opts?)` plus
    `toOpenAIAgentsTools(db, opts?)` (`@openai/agents` `FunctionTool` shape
    with BigInt-safe JSON serialization) and `toMastraTools(db, opts?)`.
  - **Python `mnemo_engine.integrations.langgraph`** (`MnemoStore`, `Item`,
    `SearchItem`): full sync + async LangGraph `BaseStore` (`get/aget`,
    `put/aput`, `delete/adelete`, `search/asearch`,
    `list_namespaces/alist_namespaces`, `batch/abatch`) with identical strict
    segment-boundary namespace isolation.
  - **Python `mnemo_engine.integrations.tools`**: `mnemo_tools(db)` returning 5
    strictly-typed callables with full annotations & docstrings for PydanticAI,
    OpenAI Agents Python SDK, and CrewAI, plus `MnemoCache` (`get`, `set`,
    `put_semantic`, `get_semantic`, `@cache.cached()`).
  - **Python v0.26.0 Decision Provenance parity**: added `confirm()`, `why()`
    (with secret & home-path redaction + `rendered`), `brief()` (with
    `markdown`), `refs`/`confirm`/`confirmed_by` kwargs on
    `remember`/`remember_text`, and `confirmed_only` on `recall`/`recall_text`.
  - Added `docs/integrations.md` with copy-paste recipes for all 5 adapters
    plus Claude Agent SDK via native `mnemo serve --mcp`.
- **5-target npm packaging, OIDC Trusted Publishing pipeline & docs refresh**
  (`v0270-3`, `REV-033.1`, `REV-033.2`):
  - Added `.github/release-npm` (default `false`, mirroring
    `.github/release-mobile`), `npm` (`auto`/`true`/`false`) `workflow_dispatch`
    input, and full 5-target npm build/pack/smoke/publish pipeline in
    `.github/workflows/release.yml` (`darwin-arm64`, `darwin-x64`,
    `linux-x64-gnu` on `ubuntu-22.04`, `linux-arm64-gnu` via `cargo-zigbuild`
    targeting `glibc <= 2.35`, `win32-x64-msvc`, strip + LTO, `< 30 MiB`
    binary ceiling, Linux ELF `GLIBC <= 2.35` check, 5-runner isolated
    clean-install smoke via `pack-npm.mjs` + `smoke-packed.mjs`, and
    platform-first OIDC publish requiring `Node >= 22.14.0`, `npm >= 11.5.1`,
    and `id-token: write` with `--provenance --access public`).
  - Documented the 1-time 6-package `@emnemo` npm org OIDC bootstrap in
    `RELEASING.md`; refreshed `mnemo/bindings/node/README.md`,
    `mnemo/guide/guide.md` + `llms-full.txt`, `mnemo/README.md`, and
    `mnemo-python/README.md`; added npm manifest parity tests in
    `mnemo/tests/release_names.rs`.

## [0.26.0] — 2026-12-10

"Decision Provenance": 4-state epistemic provenance (`[Fact]`, neutral legacy
`[Unconfirmed]`, explicit `[Hypothesis]`, `[Stale | drifted]` / `[Superseded]`,
and strict `[Unknown]` gaps), `mnemo confirm` (`--from-commit` `Mnemo-Ref:`
trailer support) & MCP `confirm`, `remember`/`update` `--epistemic`/`--confirm`,
`recall --confirmed`, `mnemo why` and `mnemo brief` (CLI + MCP + read-only
`BrainSet`, strict `>= 0.55` `[Unknown]` gate, privacy/secret/home-path
redaction, `--pr` `Mnemo-Ref:` trailers, zero shadow Git branches or committed
raw transcripts), `mnemo inspect` epistemic badges & default-on 1-click
`POST /api/confirm` with 5-layer loopback CSRF defense (`--read-only` /
`MNEMO_INSPECT_READ_ONLY=1` opt-out), zero-extra-turn capture-on-finish
consolidation nudges (`task update ready|done` + `UserPromptSubmit`/`PreInvocation`;
strictly opt-in `MNEMO_STOP_CONSOLIDATE=1`), default-on two-tier `PreToolUse`
edit guardrails across all 5 hook-capable editors (including Antigravity
`PreInvocation` and Codex multi-file `apply_patch`), and polish fixes (`doctor`
`essence_freshness` check and `MNEMO_PERSONAL_BRAIN` symlink gate). No file
format or encryption change — stays v9. The Swift and Android packages aren't
published in this release: they stay at 0.20.0 (`.github/release-mobile` is
`false`).

### Added

- **4-state epistemic provenance & confirmation** (`v0260-1`):
  - Derived epistemic classification (`EpistemicState`: `[Fact | source]` /
    `[Fact · confirmed by <actor>]`, neutral legacy `[Unconfirmed]`, explicit
    `[Hypothesis]`, `[Stale | drifted]` / `[Superseded]`, and strict
    `[Unknown]` gaps) over `_mnemo.epistemic`, `_mnemo.confirmed_at`,
    `_mnemo.confirmed_by`, and `_mnemo.confirmed_via` metadata (zero format
    bump, stays v9).
  - Added `mnemo confirm <id|key>` (and `--from-commit <rev>` reading
    `Mnemo-Ref:` git trailers) plus MCP `confirm` tool, `--epistemic` /
    `--confirm` flags on `remember` and `update`, and `recall --confirmed`
    (with an actionable empty hint when only unconfirmed facts match).
- **Decision archaeology (`why`) & session handoff briefs (`brief`)**
  (`v0260-2`):
  - Added `mnemo why <target>` (CLI + MCP `why` + read-only `BrainSet`
    federation) for deterministic provenance timelines across exact `--ref`,
    key, ULID, local file SHA-256, keyed supersession chains, 1-hop `--link`
    context, and a strict `>= 0.55` hybrid confidence gate (emitting explicit
    `[Unknown]` / `[Unknown · no confirmed Fact yet]` gaps instead of low-score
    padding), with `--as-of YYYY-MM-DD`, `--between D1..D2`, `--budget`,
    `--attach`, and `--format text|json`.
  - Added `mnemo brief` (CLI + MCP `brief`) with `--since <YYYY-MM-DD|git-ref>`
    (including git-touched file `[Unknown]` gap detection), `--ref <prefix>`,
    `--pr` `Mnemo-Ref:` trailers (zero shadow Git branches or committed raw
    transcripts), `--budget`, and `--format markdown|json` — unconditionally
    redacting secrets and literal local home paths while excluding
    `Visibility::Private` records, unverified `SECURITY` findings, and raw
    prompt turns.
- **`mnemo inspect` epistemic badges & 1-click confirmation** (`v0260-2`):
  - Added epistemic badges/counts and `?epistemic=needs_confirm` filter across
    `/api/overview`, `/api/memories`, and `/api/history`.
  - Added default-on `POST /api/confirm` 1-click confirmation for
    `[Unconfirmed]` and `[Hypothesis]` records protected by a 5-layer loopback
    CSRF defense (strict `Host` check, exact `application/json` `Content-Type`
    with zero CORS, `Origin` / `Sec-Fetch-Site: same-origin` validation,
    `X-Mnemo-Token` header rejecting query-param `?t=` on POST, and `<= 4 KiB`
    strict JSON schema), with 409 refusal on tombstoned/superseded/system
    records and `--read-only` / `MNEMO_INSPECT_READ_ONLY=1` opt-out (`403`).
- **Capture-on-finish consolidation nudges** (`v0260-3`):
  - Default-on nudges cost zero extra LLM turns: `mnemo task update <slug>
    --status ready|done` prints a 1-line stderr advisory when non-marker turns
    or git changes occurred since task start without a recorded decision/fact
    (never altering stdout or exit code); `UserPromptSubmit` / `PreInvocation`
    adds a 1-line next-turn advisory (deduped max 1× per session and git `HEAD`
    via `sidecar_notes`) when `>= MNEMO_CONSOLIDATE_TURNS` (default 12)
    non-marker turns or a new commit landed since the last fact write.
  - Strictly opt-in `MNEMO_STOP_CONSOLIDATE=1` Stop-hook consolidation
    continuation (off by default, loop-guarded via `stop_hook_active`,
    `loop_count > 0`, and Antigravity `continuationActive` / `terminationReason`,
    capped at 1× per session via `sidecar_notes`).
- **Default-on two-tier `PreToolUse` edit guardrails across 5 editors**
  (`v0260-3`):
  - Added `mnemo hook pre-tool-use --client <client>`: strictly advisory (exit
    0, never blocks edits, never emits `permissionDecision`, `permission`,
    `decision: "allow"`, or `updatedInput`), exact `--ref` file and ancestor
    directory path matching with a fast single-line `sidecar_notes` ref-cache
    (`hook.guardrail-refs` with 256-bit bloom fallback so unanchored paths exit
    without opening the brain), per-`(session_id, canonical_rel_path)` dedupe,
    `VisibilitySet::DEFAULT`, `<= 600` bytes (Tier 1 `[GUARDRAIL]` confirmed
    `[Fact]` and drifted confirmed `[Stale]` always first; Tier 2 `[HEADS-UP]`
    hypotheses in remaining budget collapsing overflow to
    `+N hypotheses; run mnemo why <path>`), and `MNEMO_GUARDRAILS=off` runtime
    escape hatch.
  - Wired by `mnemo onboard` across Claude Code (`PreToolUse`), Cursor
    (`preToolUse`), OpenAI Codex (`PreToolUse`, including multi-file
    `apply_patch` header parsing), and Devin/Windsurf (`PreToolUse`) with
    `--guardrails` / `--no-guardrails`, bare re-run preservation, and `--undo`
    parity. Antigravity never wires `PreToolUse` or `decision: "allow"` and
    delivers edit guardrails via `PreInvocation` (`injectSteps`).

### Fixed

- **`mnemo doctor` essence freshness check** (`REV-023.2`, `v0260-1`): flags
  stale project essence snapshots alongside format, ref-drift, and hygiene
  checks.
- **`MNEMO_PERSONAL_BRAIN` symlink gate** (`v0260-1`): allows explicit
  `MNEMO_PERSONAL_BRAIN` overrides under symlinked ancestor directories (such
  as macOS `/tmp` → `/private/tmp`) while keeping `refuse_link` enforced on the
  default `~/.mnemo/personal.mnemo` path.

## [0.25.0] — 2026-12-09

"Attached Brains": session-side multi-brain federation (`BrainSet`), calibrated
embed-once federated recall with per-brain trust/provenance framing, CLI
`--attach` / `MNEMO_ATTACH` / `--brain`, `mnemo init --personal`, 7-editor
`mnemo onboard --with-personal` / `--attach`, bounded read-only hooks, MCP
server `BrainSet` integration (eager, lazy `roots/list`, unbound-primary
read-only attach, and lock-free TOCTOU confirmation gate on `:rw` attached
`forget`), Python `mnemo_engine.BrainSet` bindings, and dogfood hygiene fixes
(no file format or encryption change — stays v9; single-brain writes only, no
cross-file transactions). The Swift and Android packages aren't published in
this release: they stay at 0.20.0 (`.github/release-mobile` is `false`).

### Added

- **Core `BrainSet` engine** (`v0250-1`):
  - Session-side multi-brain federation via `--attach alias:path[:ro|:rw]` (zero
    file-format bump, stays v9; single-file invariant preserved with no
    in-file pointers or cross-file transactions).
  - Independent OS Keychain / passphrase keys and independent per-file locks
    per attached brain, graceful degradation when an attached brain is missing
    or locked, canonical-path deduplication against primary self-aliasing,
    auto-discovered symlink refusal (`RB-011.2`), and strictly single-brain
    writes (refusing `:ro` targets with `ReadOnlyAttachment`).
- **Calibrated embed-once federated recall & trust framing** (`v0250-1`):
  - Embeds the query once and federates across primary and attached brains
    with raw-BM25 fallback calibration (`<= 0.65`) when embedders differ,
    primary score preference (`1.0x` primary vs `0.90x` attached), a `65%`
    primary `max_bytes` floor, and `guide::FEDERATED_FRAMING` per-brain
    trust/provenance framing with degraded notices inside the framed payload.
- **CLI `--attach`, `init --personal`, 7-editor `onboard`, and bounded hooks**
  (`v0250-2`):
  - Added repeatable `--attach`, `MNEMO_ATTACH` env var, and explicit `--brain`
    targeting on CLI `recall` / `remember` / `update` / `forget` / `about` /
    `boot` / `doctor` / `serve`.
  - Added `mnemo init --personal` (`~/.mnemo/personal.mnemo`) and 7-editor
    `mnemo onboard --with-personal` (`:ro` default) / `--personal-rw` /
    `--without-personal` / repeatable `--attach`, refusing `--scope project`
    with personal attachments, preserving existing attachments on bare re-run,
    and wiring Codex TOML parity.
  - Added bounded read-only hook recall across attached brains (`<= 500ms`
    budget, `VisibilitySet::DEFAULT`, strictly primary-only `Stop` capture).
- **MCP server `BrainSet` & Python `mnemo_engine.BrainSet`** (`v0250-3`):
  - Wired `--attach` and `MNEMO_ATTACH` into eager (`--shared`) and lazy
    (`roots/list` + `roots/list_changed` rebinding) MCP server entrypoints,
    supporting unbound-primary read-only `recall` / `about` / `boot` / `doctor`
    while refusing writes without an explicit `:rw` target (`REV-029.3`).
  - Added explicit `brain` routing on MCP `recall` / `remember` / `update` /
    `forget` (coordination, threads, cache, and essence remain primary-only),
    read-only attached summaries in `about` / `boot` / `doctor`, and full
    lock-free two-path confirmation gate + write-lock TOCTOU `preview_hash`
    re-verification (binding brain alias + full content + `_mnemo.status`) on
    attached `:rw` `forget` (`RB-024.2`, `REV-029.4`).
  - Exposed `mnemo_engine.BrainSet` in `mnemo-python` (`primary_path=None`,
    context manager, `.attach`, `.set_embedder`, `.recall_text`, `.recall`,
    `.remember_text`, `.status`), mapping `ReadOnlyAttachment` to
    `ReadOnlyError`, with end-to-end Python tests.
- **Refreshed guide, `llms-full.txt`, and crate READMEs** (`v0250-3`):
  - Updated `mnemo/guide/guide.md` (including the `REV-029.1` personal-brain
    hygiene rule), regenerated `llms-full.txt`, and updated `mnemo/README.md`
    and `mnemo-python/README.md`.

### Fixed

- **Dogfood hygiene fixes** (`v0250-1`):
  - Carved out `tests/fixtures/**` from `mnemo doctor`'s tracked `*.mnemo`
    git-hygiene warning so test fixtures do not trigger false positives.
  - Auto-redacted local home directory paths during `mnemo export --git`.

## [0.24.0] — 2026-12-08

"Smarter memory": marker-only turn folding and harness-only turn skipping,
curation metadata with expiry and git-anchored `mnemo stale`, safe near-duplicate
detection and supersede-only `mnemo dedupe`, essence resolved-item folding,
L1/L2 thread foraging (`thread list|search|read` in CLI and MCP), zero-API-key
4-phase `mnemo consolidate --candidates` and MCP `consolidate` prompt,
privacy-safe `mnemo snapshots diff`, `mnemo doctor` health/security checks (CLI
and MCP tool/prompt), and a lock-free two-path MCP destructive confirmation gate
(no file format or encryption change — stays v9; zero external LLM API keys).
The Swift and Android packages aren't published in this release: they stay at
0.20.0 (`.github/release-mobile` is `false`).

### Added

- **Marker-only turn folding & harness-only turn skip** (`v0240-1`):
  - Folds marker-only turns (`<= 512` bytes) on save/ingest and during
    `mnemo compact`, reporting `folded_marker_turns` in `CompactReport` (Rust
    and `mnemo-python`), tracking `_mnemo.folded_turn_ids` in `LayerCache` for
    idempotency, and embedding real text only.
  - Skips harness-only `<task-notification>` and Antigravity `<SYSTEM_MESSAGE>`
    turns in `mnemo hook` transcript capture.
- **Curation metadata, `--expires`, `--ref`, `--link`, provenance & `mnemo stale`**
  (`v0240-1`):
  - Added unified `--expires <duration>` on `Memory::ttl_secs` in CLI
    `remember`/`update` and MCP `expires`.
  - Added repeatable artifact-agnostic `--ref` (e.g. `file:<path>[@<commit>]`,
    `git:<sha>`, `pr:<n>`, `doc:<name>[@<ver>]`, `campaign:<slug>`,
    `url:<url>`, `ticket:<id>`), repeatable `--link`, and L0->L2 provenance
    (`--source-thread`, `--source-turns`).
  - Added expiry + git-anchored `mnemo stale` (`--format text|table|json|jsonl`)
    to surface expired facts and facts whose git-anchored file refs have drifted.
- **Safe near-duplicate detection & merge (`mnemo dedupe`)** (`v0240-1`):
  - Added `Mnemo::find_duplicates`, `Mnemo::apply_dedupe`, and `mnemo dedupe`
    requiring cosine `>= 0.94`, Jaccard `>= 0.55`, and passing an exact
    identifier/version/numeric mismatch guard.
  - Operates on live `ROW_KIND_FACT` records only, defaults to
    `VisibilitySet::DEFAULT` (`public,team`, with optional `--visibility`),
    forbids cross-key or cross-visibility merges, defaults to dry-run
    (`--apply` to commit), and supersedes duplicates via `_mnemo.superseded_by`
    without erasing history.
- **Essence resolved-item folding** (`v0240-1`):
  - `mnemo essence render` now folds resolved items by default
    (`- +N resolved (essence render --all)`), with `--all` (CLI) and
    `include_resolved` (MCP) to expand them.
- **L1/L2 thread foraging (`thread list|search|read`)** (`v0240-2`):
  - Added strictly read-only `Mnemo`/`SharedMnemo` thread listing, search, and
    bounded read APIs (`#[non_exhaustive]` `Serialize`), CLI
    `mnemo thread list|search|read`, and MCP `thread_list`, `thread_search`, and
    `thread_read`.
  - Scoped non-marker BM25+identifier turn search keeps fact BM25 IDF and recall
    scores completely unpolluted.
- **Zero-API-key 4-phase `mnemo consolidate --candidates` & MCP `consolidate`
  prompt** (`v0240-2`):
  - Added strictly read-only 4-phase (`Orient -> Gather -> Deltas -> Verify`)
    consolidation candidates output in CLI (`mnemo consolidate --candidates`,
    styled via `term.rs`) and paired MCP `consolidate` prompt (`prompts/list`,
    `prompts/get`).
- **Privacy-safe `mnemo snapshots diff`** (`v0240-2`):
  - Added `Mnemo::snapshot_diff`, `SharedMnemo::snapshot_diff`, and CLI
    `mnemo snapshots diff [PATH] <TXN_A> <TXN_B> [--include-private] [--format text|json]`,
    omitting private records and unverified `SECURITY` findings by default.
- **`mnemo doctor` health & security diagnostics (CLI + MCP tool & prompt)**
  (`v0240-3`):
  - Added strictly read-only `Mnemo::doctor` / `SharedMnemo::doctor`, CLI
    `mnemo doctor [--verify] [--format text|json]`, MCP `doctor` tool, and MCP
    `doctor` prompt covering all 8 health and hygiene checks (`storage` format,
    snapshots, and `--verify` page/record + ANN index verification; `stale`
    expired/git-drifted refs; unresolved merge `conflicts`; near-`duplicates`;
    accepted `findings` count without leaking unverified `SECURITY` titles or
    `group_key`; `marker_turns` bloat; `git_hygiene` for tracked
    `.claude/settings.local.json`, `MEMORY.md`, or `*.mnemo`; and
    `binary_freshness`).
- **Lock-free two-path MCP destructive confirmation gate** (`v0240-3`):
  - Gates destructive MCP operations (`forget`, `essence` with `op: "remove"`,
    and `commit_deltas` with `essence_ops` `kind: "remove"`) while leaving
    normal writes ungated.
  - Gathers a brief READ-locked preview and 12-char `preview_hash` (hashing full
    record content and status) and releases all locks before prompting: Path A
    uses native MCP `elicitation/create`, Path B returns a framed dry-run
    preview requiring `confirm: true` plus the matching `preview_hash`, and the
    write-lock window re-verifies `preview_hash` right before mutating (TOCTOU
    guard).
- **Refreshed guide & `llms-full.txt`** (`v0240-3`):
  - Updated `mnemo/guide/guide.md` and regenerated `llms-full.txt` documenting
    all `v0.24.0` workflows (`stale`, `dedupe`, `thread list|search|read`,
    `consolidate`, `snapshots diff`, `doctor`, and MCP confirmation).

### Changed

- **Pinned `serde` update** (`v0240-1`, `decision.serde-1-0-230`):
  - Bumped pinned `serde = "=1.0.229"` to `"=1.0.230"` in `mnemo/Cargo.toml`
    and refreshed `mnemo/Cargo.lock` and `mnemo-python/Cargo.lock` after
    crates.io yanked `serde 1.0.229`.

## [0.23.0] — 2026-12-08

Full Antigravity hook parity, four more AI coding editors in `mnemo onboard`
(OpenAI Codex, VS Code / GitHub Copilot, Windsurf / Devin Desktop, and Gemini
CLI), Claude Code auto-memory and Markdown import (`mnemo import --from
claude-memory|markdown`), and live `mnemo watch` 24-row + milestone polish (no
file format or encryption change — stays v9). The Swift and Android packages
aren't published in this release: they stay at 0.20.0 (`.github/release-mobile`
is `false`).

### Added

- **Antigravity full hook parity** (`v0230-1`, `REV-026.1`):
  - Added `TranscriptFormat::AntigravityJsonl` to parse Antigravity's JSONL
    transcripts (`step_index`/`source`/`type` — `USER_INPUT`,
    `PLANNER_RESPONSE`, `GENERIC`, stripping `<USER_REQUEST>`,
    `<CONTEXT_SUMMARY>`, `<ADDITIONAL_METADATA>`, and
    `<USER_SETTINGS_CHANGE>` wrappers, omitting tool output by default, and
    redacting known secret shapes) in `mnemo/src/transcript.rs` and
    `mnemo thread ingest --format antigravity-jsonl`.
  - Added `Client::Antigravity` to `mnemo hook` (`session-start`,
    `user-prompt` / `pre-invocation`, and `stop`, with `{}` JSON fallback on
    early no-op exits).
  - Wired plugin-root `.agents/plugins/mnemo/hooks.json` (flat named-hook
    schema) into `mnemo onboard --client antigravity` (plus idempotent re-run
    and clean `--undo`), and bundled `integrations/antigravity/hooks.json`.
- **Four more editors in `mnemo onboard`, `mcp install`, `hook`, and `--undo`**
  (`v0230-2`, `REV-026.2`, `REV-026.3`, `REV-026.5`, `REV-015.1`, `REV-015.3`,
  `REV-015.4`):
  - **OpenAI Codex:** zero-dependency section-scoped comment-preserving TOML
    editor (`[mcp_servers.mnemo]` in `.codex/config.toml`) and
    `.codex/hooks.json` (`Client::Codex`, never forging `[hooks.state]` or
    trust flags).
  - **VS Code / GitHub Copilot:** `.vscode/mcp.json` (`servers.mnemo` with
    `"type": "stdio"`) and isolated `.github/instructions/mnemo.instructions.md`
    (never colliding with Claude Code's `.mcp.json` or modifying a repo's
    shared `.github/copilot-instructions.md`).
  - **Windsurf / Devin Desktop:** `.devin/mcp_config.local.json`, top-level
    `.devin/hooks.v1.json` (`Client::Devin` with `windsurf` alias and
    `post-compaction` hook alias), and always-on rule `.devin/rules/mnemo.md`.
  - **Gemini CLI:** `.gemini/settings.json` (MCP-only) with strict
    non-Antigravity auto-detection so an Antigravity-only `~/.gemini` install
    is never mistaken for Gemini CLI.
- **Claude Code auto-memory & Markdown import** (`v0230-3`, `REV-026.4`,
  `REV-018.3`):
  - Extended `mnemo import` with `--from <jsonl|claude-memory|markdown>` while
    preserving default `--from jsonl` (`mnemo import <PATH> <FILE>`) 100%
    backward-compatibly.
  - `--from claude-memory` auto-discovers `~/.claude/projects/<encoded>/memory`
    (encoding non-alphanumeric separators including `/` and `.` to `-`, or
    accepting an explicit path), parses both nested `metadata.type` and
    top-level `type` frontmatter (`feedback` -> `procedural`, `project` ->
    `episodic`, `user`/`reference` -> `semantic`) plus `name`/`description`,
    stamps `metadata.{imported_from,source_file,claude_type}`, and skips pure
    bullet-link index lines in `MEMORY.md` when sibling `*.md` topic files
    exist.
  - `--from markdown` imports single `.md` files (splitting on `##` H2 headings
    outside code fences when `>1` H2 section exists) or walks directories
    skipping `.git/`, `node_modules/`, and `target/` within safe size/count
    bounds.
  - Deterministic keys (`import.claude.<stem>`, `import.md.<relpath-slug>`,
    customizable via `--prefix`) guarantee idempotent re-runs (`Unchanged` when
    identical, supersedes when edited), run `redact::secrets` on every entry,
    support strictly read-only `--dry-run` (zero writes or `wal_seq` bump), and
    output `--format text|json` counts (`added`, `updated`, `unchanged`,
    `skipped`, `redacted_secrets`).
- **Refreshed guide & `llms-full.txt`** (`v0230-3`):
  - Updated `mnemo/guide/guide.md` and regenerated `llms-full.txt` covering all
    7 onboarded editors, `mnemo import --from claude-memory|markdown`, and
    `mnemo watch`.

### Fixed

- **`mnemo watch` 24-row live scroll & milestone prefix preference**
  (`v0230-3`):
  - Added `term::detect_height` (`LINES` env -> Unix `tcgetwinsize` -> fallback
    `24`), clamped live inline-redraw frames to terminal rows (replacing the
    last row with dim `... N more lines (resize taller or use --once)` on
    overflow), omitted the trailing `\n` on the final line of each live frame,
    moved cursor up `prev_lines.saturating_sub(1)` rows (`\r` only when
    `prev_lines <= 1`), and wrote `\n\x1b[?25h` in `CursorGuard::drop`.
  - Updated `coordination_snapshot` milestone sorting to prefer release-style
    prefixes (`v\d+`, e.g. `v0230`) over review prefixes (`rev`, `rb`), falling
    back to non-release prefixes only when no `v\d+` tasks exist.

## [0.22.1] — 2026-12-07

Coordination observability, live terminal dashboard (`mnemo watch`), cohesive
`emnemo` Terminal UI Design System, and an on-brand refresh of the existing
`mnemo inspect` read-only web portal (no file format or encryption change —
stays v9). The Swift and Android packages aren't published in this release:
they stay at 0.20.0 (`.github/release-mobile` is `false`).

### Added

- **Shared read-only `CoordinationSnapshot` & live waiter visibility**
  (`v0221-1`, `REV-024.4`, `REV-024.5`):
  - Added `Mnemo::coordination_snapshot` and `SharedMnemo::coordination_snapshot`
    (plus `CoordinationSnapshot::refresh_waiters` for zero-KDF sidecar polling),
    returning `#[non_exhaustive]` `Serialize` structs covering brain/sync stats,
    agents/waiters/cooldowns, unread inbox counts, tasks by status + milestone
    rollups, and findings counts while excluding `group_key`, `private`
    messages, and unverified `SECURITY` findings.
  - Extended `hook.wait.<hash>` sidecars with backward-compatible live state
    (`v1 <token> <pid> <state> <unix_ts> [detail]`), PID liveness checks, and
    clean-exit removal; surfaced live waiter PIDs, `Held(...)` state, and
    remaining cooldown in `mnemo claim who` (text & JSON) and MCP `claim who`.
  - Added creator wake (`_mnemo.creator_wake_len`) on `ready`/`blocked` task
    transitions (`creator != actor`, once per transition, deduped alongside
    direct messages in one `WakeItems::Now` batch).
- **Terminal UI Design System & `mnemo watch`** (`v0221-2`, `REV-025.1`,
  `REV-024.5`):
  - Added the `Terminal CLI` specification to `docs/brand.md` locking the
    3-tier color downgrade (`TrueColor` -> `256-color` -> `16-color` -> plain
    for `NO_COLOR`, `TERM=dumb`, non-TTY pipes, and `--format json`), default
    terminal fg + dim ink rule, brand teal/mint/amber/crimson palette, ANSI
    italic `emnemo` wordmark, unified UTF-8/ASCII glyphs paired with plain
    English, borderless phone-safe layout (`<52` / `52–99` / `>=100` clamped
    88 cols, hanging indents never bleeding to col 0, 10-col phone vs 16-col
    standard ASCII `###` percentage bars), and compact 7-col sealed-file `M`
    ASCII header (`<=28` cols total), strictly omitted on `--format json`,
    non-TTY pipes, hooks, and `mnemo boot`.
  - Extracted `onboard.rs`'s `Pen` into shared lightweight
    `mnemo/src/bin/mnemo/term.rs` (zero `ratatui`/`crossterm`, preserving
    `#![forbid(unsafe_code)]`, using existing `rustix` `termios` for safe Unix
    TTY width detection), migrated `onboard.rs` tags from generic green/yellow
    to brand teal/amber, and added compact interactive TTY headers to `onboard`,
    `about`, and `sync status`.
  - Added `mnemo watch` (`--once`, `--interval`, `--format text|json`,
    `--no-clear`, `--width`), a strictly read-only live terminal dashboard over
    `SharedMnemo::coordination_snapshot` with inline cursor-up redraw and
    clean cursor restore.
- **On-brand `mnemo inspect` web portal refresh** (`v0221-3`,
  `spec.v0212-inspect`, `REV-024.5`, `REV-025.1`):
  - Refreshed the existing read-only `mnemo inspect` page (`inspect.rs` +
    `inspect.html`, strictly GET-only, loopback + Host + session token, zero
    HTML sinks) with CSS variables solely from `docs/brand.md` (light default +
    dark via `prefers-color-scheme` and theme toggle saved in `localStorage`
    inside `try/catch`), inline 28px `logo.svg` + `emnemo inspect` wordmark,
    labelled Brain picker, read-only badge, and Auto-refresh (`Off`/`3s`/`5s`/
    `10s`) polling `/api/reload?if_changed=1` (skipping redundant KDF via
    `Mnemo::file_stamp` while refreshing live `hook.wait.*` waiter sidecars).
  - Added default `#overview` tab (preserving all legacy hashes) with 6 summary
    tiles, Live Agents & Waiters panel (milestone bar + plain-English agent
    states), Needs attention (blocked/active/ready/queued tasks, merge
    conflicts, stale records), Where the space goes (segmented bar + legend +
    placeholder-turn callout when `>25%` marker-only), and Recent changes;
    added the new `Messages` tab with agent/state filters; and added GET-only
    `/api/overview`, `/api/messages`, `/api/presence`, `/api/size`, and
    `/api/coordination` routes (every JSON route carrying `brain: "project"`).

### Changed

- **Tuned wake-up guardrails for smoother multi-agent handoffs** (`v0221-1`,
  `REV-024.4`): raised `WAKE_PER_HOUR` from `12` to `30`, lowered
  `WAKE_COOLDOWN_SECS` from `60` to `15` (keeping `PAIR_BURST=8/600s` and
  `HOP_CAP=8`), and tightened `mnemo wait`'s held re-check interval from `15s`
  to `5s`.

## [0.22.0] — 2026-12-07

End-to-end encrypted folder sync on disk (free, Apache-2.0, no file format
change — stays v9). Replicas exchange immutable, power-of-two padded,
visibility-isolated, AES-256-GCM `MNSYNC1` change-set envelopes through any
synced folder (iCloud Drive, Dropbox, Syncthing, OneDrive, or a private git
sync repo with `--allow-git-repo`) while every `.mnemo` stays on local disk
and preserves its own local PITR snapshot history. Merge and replay rules
share a zero-dependency pure core formally proved with Kani (53 CBMC proofs
covering all 6 algebraic and convergence laws, verified in CI) alongside
6,144-case property tests and targeted mutation runs. Incremental 500-record
delta import on a 100K-record (384-dim) brain runs in 0.18s at 120.4 MiB
peak RSS (~8.2× lower peak RSS than whole-file `merge_bench` ~985 MB).
Resolves `RUSTSEC-2026-0650` by bumping `serde_json` to `=1.0.157`. The
Swift and Android packages aren't published in this release: they stay at
0.20.0 (`.github/release-mobile` is `false`).

### Added

- **End-to-end encrypted folder sync (`mnemo sync`, `Mnemo::sync_*`, and
  `mnemo-python` `sync_*`)** (v0.22.0, `spec.v0220`, `RB-021.1..7`,
  `REV-024.1..3`, no file format bump — stays v9):
  - **Pure zero-dep merge/replay core & formal verification** (`v0220-1`):
    extracted `mnemo::sync::core` with `PureHasher`, fixed disjoint
    multi-part turn deduplication, and added standalone `mnemo/kani/`
    CBMC suite proving all 6 algebraic/convergence laws (53 proofs across
    4 CI shards, with `law-2` capped at `-j 1`).
  - **Reserved `_mnemo.sync` state & `MNSYNC1` envelopes** (`v0220-2`):
    stores random 256-bit `group_key` (HKDF-SHA256 via pinned `hkdf
    =0.12.4`) in encrypted `cache_dir` under reserved namespace
    `_mnemo.sync` (never a catalog `Memory`, never exposed on any public
    API/CLI/Python surface); seals visibility-isolated (`public`/`team`/
    `private`), chunked (`<= 8 MiB` uncompressed keeping turn parts and
    key slots atomic), power-of-two padded (`[4096, 64 MiB]`),
    AES-256-GCM envelopes with strict import DoS bounds, two-entry
    `fuzz_sync_envelope` target, `place_new` immutable envelope placement,
    path+host origin copy guard (`sync_clone`, `sync_new_replica`,
    `sync_rebind`), and `put_tombstone` visibility inheritance.
  - **Bounded-RSS incremental in-place apply & 3-bucket folder scanner**
    (`v0220-3`): `Mnemo::sync_import`, strictly read-only
    `sync_import_dry_run`, `sync_folder`, `sync_status` (+ `SharedMnemo`
    wrappers); 3-bucket scanner ignoring OS metadata (`.DS_Store`, `._*`,
    `Thumbs.db`, `.stfolder`), surfacing non-fatal notices for
    undownloaded/in-flight stubs (`*.icloud`, `.syncthing.*.tmp`, `*.part`,
    macOS `SF_DATALESS`), and loudly warning on cloud conflict copies;
    self-replica split-brain detection (`seq > local_seq` / `self_tags`
    GCM tag mismatch); per-peer sequence-gap isolation; bounded-RSS local
    slice apply preserving all local PITR snapshots; monotonic `hlc_last`;
    zero import->export ping-pong; 6,144-case `PROPTEST_CASES=2048`
    equivalence & convergence suite (`tests/proptest_sync.rs`); and
    targeted `cargo mutants` verification.
  - **CLI, Python bindings, `about`/`inspect`, evergreen guide, and 100K
    RSS benchmark** (`v0220-4`): `mnemo sync` subcommands (`init`, `clone`,
    `new-replica`, `rebind`, `set-dir`, `export`, `import [--dry-run]`,
    `sync`, `status`) all supporting `--format text|json` (no MCP sync tool
    in v0.22.0); 10 Python `sync_*` methods on `Mnemo` in `mnemo-python`;
    read-only sync summaries in CLI/MCP `about` and `mnemo inspect`; new
    "Sync two copies through a folder" section in `mnemo/guide/guide.md`
    (with live `sh test` check) and regenerated `llms-full.txt`; and
    `mnemo/examples/sync_bench.rs` (100K-record 384-dim brain: 500-record
    incremental delta export 1.30s / 75.6 MiB RSS, import 0.18s / 120.4 MiB
    RSS vs ~985 MB `merge_bench`; `sync_clone` 0.38s).

### Security

- Bumped `serde_json` from `=1.0.128` to `=1.0.157` (and `serde` from
  `=1.0.210` to `=1.0.229`, required by `serde_json 1.0.157`) in
  `mnemo/Cargo.toml` and `mnemo/bindings/uniffi/Cargo.toml` to resolve
  `RUSTSEC-2026-0650` (`$serde_json::private::RawValue` nesting-depth
  stack overflow).

## [0.21.2] — 2026-12-05

A patch on 0.21.1 focused on multi-agent Antigravity ergonomics and
single-call persona cold starts. `mnemo boot` and the MCP `boot` tool
return a strictly read-only, UTF-8 byte-budgeted persona packet (identity,
counts, project essence, unread inbox without marking seen, tasks, claims,
and latest thread essence). MCP coordination tools accept per-call `as`
and `role` for shared-server clients; pathless `mnemo serve --mcp` starts
lazily and binds via MCP `roots/list`; `mnemo onboard` sets up Antigravity
(workspace plugin, always-on rule, and `agy` CLI allow rules); `mnemo
claim` accepts `--token`; and `AGENTS.md` is split under Antigravity's
24 KB rule cap. No format change. The Swift and Android packages aren't
published in this release: they stay at 0.20.0.

### Added

- **Single-call persona boot (`mnemo boot` and MCP `boot`)** (v0212-5,
  REV-023.1): returns one strictly read-only, UTF-8 byte-budgeted
  cold-start packet (default 6,000 bytes, cap 16,384, proportional
  section shares with leftover redistribution) under `guide::FRAMING`
  with all brain strings escaped via `guide::escape_brain`: identity and
  live memory counts, project essence, unread inbox count and compact
  items (`id`, `from`, `subject`, `refs`) without calling `mark_seen` or
  mutating presence/access stats, open owned tasks, queued tasks for the
  role, `ready` tasks awaiting review by the creator, active claims
  (`topic`, `expires_at`), and the explicit (`--thread` / `thread`) or
  agent's latest thread's own essence via `essence_own` (never
  duplicating project essence). CLI supports `--as`, `--role`,
  `--budget`, `--thread`, `--format text|json`, and pathless project
  brain discovery; MCP `boot` runs under a shared read lock only
  (`is_read_tool("boot") == true`) with per-call `as`/`role` support and
  `valid_agent_id` validation.
- **MCP coordination tools accept per-call `as` and `role`** (REV-022.2,
  v0212-3): `task`, `inbox`, `claim` and `finding` take optional string
  arguments `as` and `role` that override `MNEMO_AGENT` and `MNEMO_ROLE`
  for that call (with the same validation, presence update and author
  stamp as the CLI's `--as` and `--role`), so clients that share one MCP
  server across conversations (such as Antigravity) can identify each
  caller per call without changing Claude Code's per-process behaviour.
  `remember`, `update` and `essence` accept optional `as` for the author
  stamp only (no `role`). Messages that refuse or narrow for want of an
  agent now name `as`, and the guide documents the shared-server path.
- **Lazy unbound startup and MCP `roots/list` binding for pathless
  `mnemo serve --mcp`** (v0212-4, REV-022.3): when started with no path
  argument and no `-C` outside a git repository (such as a global plugin
  launched from its `pluginRoot`) or in a repository without a brain yet,
  the server now starts in an unbound state so the MCP handshake, `ping`,
  listing methods and `resources/read` of `mnemo://guide` succeed cleanly
  while brain-backed calls return an actionable error (`mnemo onboard` /
  `mnemo init`). If the client advertises `capabilities.roots`, the server
  queries `roots/list` (percent-decoding Unix and Windows `file://` URIs),
  binds to the first root with an existing `.git/mnemo/project.mnemo`
  (never creating one), and rebinds or unbinds cleanly on
  `notifications/roots/list_changed`. Explicit paths and `-C` keep
  fail-fast startup.
- **`mnemo onboard` sets up Antigravity** (`--client antigravity`, or found
  by `~/.gemini/antigravity` or `agy`): a workspace plugin under
  `.agents/plugins/mnemo/` (`plugin.json` and `mcp_config.json`, with
  `-C <repo>` and the binary's full path in local scope or bare `mnemo`
  pathless in project scope), the guide's card as an always-on rule
  (`.agents/rules/mnemo.md`), and `agy` CLI `permissions.allow` rules for
  `mnemo wait`, `inbox`, `ack` and `mcp(mnemo/*)` / `mcp(mnemo_mnemo/*)` in
  `~/.gemini/antigravity-cli/settings.json` (never touching
  `~/.gemini/config/config.json`). Local scope leaves the three workspace
  files out of git via `.git/info/exclude`; `--undo` removes them along
  with any legacy onboard entry in `~/.gemini/config/mcp_config.json`
  (v0212-2, v0212-4, REV-022.3, REV-022.4).
- **`mnemo claim renew|release|check` take the token as `--token <TOKEN>`
  too**, the way agents first try it. The token after the topic keeps
  working; giving neither or both is refused (v0212-1).
- **`robots.txt` on the site** (https://emnemo.com/robots.txt): it allows
  every crawler and names the sitemap. The site's assembly check lists it
  among the addresses that must keep working (v0212-1).

### Changed

- **`AGENTS.md` is split in two** so Antigravity, which loads it as a rule
  and cuts a rule file at 24,000 bytes, reads all of it. `AGENTS.md` keeps
  the orientation and the multi-agent coordination rules; the developer
  reference (the layout, build and test, conventions, where each kind of
  change goes, CI, the format-version policy and the standing MessagePack
  rule) moves word for word to `docs/dev-guide.md`, which it points to. A
  test keeps `AGENTS.md` under 24,000 bytes (agents-md-split).

## [0.21.1] — 2026-11-24

A patch on 0.21.0. `mnemo backup` makes a checked, encrypted copy of a
brain while sessions keep using it. `mnemo task take <slug>` and `mnemo
task update --after` let agents take the task a message names and change
a task's order. The plugin for Claude Code gains a launcher and the
directory's fields, and plugins for Gemini CLI, Codex and Antigravity
join it. No format change. The Swift and Android packages aren't
published in this release: they stay at 0.20.0.

### Added

- **`mnemo backup [PATH] <DIR>`** (and `Mnemo::backup_to`): a consistent
  copy of the brain, still encrypted, taken under its shared lock (sessions
  go on reading; a write waits for the copy) and checked as `verify` does
  before it's renamed into place as `<DIR>/mnemo-YYYY-MM-DD.mnemo`. A second
  backup the same day replaces that day's copy, and the report says so (a
  `replaced` line; `"replaced": true` in JSON, `BackupReport::replaced`);
  `--keep N` (default 3) removes the oldest dated copies past N and nothing
  else. DIR is created 700 and the copy is 600. Refuses a DIR inside a git
  working tree, the brain's own directory, and a brain with unfinished
  work (`mnemo verify --recover` finishes it); a refusal names DIR as an
  absolute path without `.` or `..` segments (v0211-6b). The guide has a short "Back up the brain"
  section: the key's backup is the recovery code, kept apart (v0211-1, G13)
- **`mnemo task take <slug>`** (and `Mnemo::task_take`, the MCP `task`
  tool's `take`): take the task a pointer names, as `task next` takes one,
  with the same claim. It's refused when the task's `after` tasks aren't
  done (it names them), when it's `ready` or `done`, and when another
  agent's claim on it is live (v0211-2, G17)
- **`mnemo task update <slug> --after <slugs>`** (and
  `Mnemo::task_set_after`, the MCP `update` with `after`): a task's creator
  changes what it waits for, refusing a cycle; the change is a note in its
  history (v0211-2, G17)
- **Plugins for Gemini CLI, Codex and Antigravity**, beside the Claude
  Code plugin: `gemini-extension.json` at the root (Gemini CLI installs
  the repository), a Codex marketplace (`.agents/plugins/marketplace.json`,
  the plugin in `integrations/codex/`) and `integrations/antigravity/`.
  Each has the MCP server and the guide's skill (Gemini: its context file);
  none has hooks, which speak Claude Code's and Cursor's formats only
  (v0211-3)

### Changed

- The guide says a task or finding a merge renamed (`<name>-merge-2`)
  stays flagged while the rename stands, as the 0.21.0 notes do (v0211-2)
- **Every plugin runs `mnemo` through a launcher in the plugin,**
  `scripts/mnemo.sh`: `$MNEMO_BIN`, `mnemo` on the PATH, then
  `~/.local/bin` and `~/.cargo/bin`, which an app started from the Dock
  may not have on its PATH; without one it says how to install `mnemo`,
  and a hook still exits 0. The Claude Code plugin's server and hooks run
  it from `${CLAUDE_PLUGIN_ROOT}`, and its manifest gains the version, the
  author, an icon, the hosts it reaches (`huggingface.co`, the built-in
  model's one-time download) and links; each plugin's README says what it
  runs and what leaves the machine (v0211-3)
- The site's headline is "Every agent you run, remembering and
  coordinating as one", with the social card to match
  (handoff-site-headline)
- **The site is https://emnemo.com/** (it was
  `toarchkumar.github.io/mnemo`, which now redirects there): the install
  commands (`curl -fsSL https://emnemo.com/install.sh | sh`, `irm
  https://emnemo.com/install.ps1 | iex`), the guide, `llms.txt`, the
  plugins and the packages' homepage all name it. The site's wordmark is
  *em*nemo, on the page and the social card; the command, the file and
  the packages stay `mnemo`, `.mnemo` and `mnemo-engine` (v0211-6h,
  v0211-6c)

## [0.21.0] — 2026-11-23

Two copies of one brain become one again. `mnemo merge <a> <b> -o <out>`
(and `Mnemo::merge_files`, and `merge_files` in Python) merges two
diverged copies into a new file: deletes by id first, one version per
record, a key's versions as one chain, each kind by its own rule (essence
items, tasks and findings by their history), and a conflict copy, a
flag and a line in the report wherever both copies changed the same
thing. The same copies give the same output in any order and grouping.
To make that possible every write now carries a clock stamp and its
version, and a delete leaves a small tombstone. `about` and `mnemo
inspect` show what a merge flagged. No format change: older builds read
the new metadata and carry it through. The Swift and Android packages
aren't published in this release: they stay at 0.20.0.

### Added

- **The merge groundwork: a clock stamp on every write, and tombstones**
  (v0210-1, spec.v0210 step 1, 13.7). Every write and in-place update
  from this build stamps `_mnemo.hlc`, a hybrid logical clock in wall
  milliseconds that a handle bumps past the largest stamp it has written
  or read, so it never goes backwards; compaction and re-embedding copy
  a record with its stamp, and older builds carry it through as metadata.
  A delete (`forget`, `essence remove`, `thread forget`, a message prune,
  a discarded session) now also writes a tombstone: an engine record
  (`_mnemo.kind: tombstone`) holding the deleted id, its key and owner
  when it was keyed, a stamp past the deleted record's, and the time,
  never any of its content; a deleted turn's also names its thread and
  turn id, so a merge removes every copy of the turn (RB-019.2). A
  message prune leaves none: a merge drops what compaction drops, so a
  message pruned at the default keep time can't come back (RB-019.7).
  Tombstones stay out of recall and the search
  indexes like other engine records, are counted on their own
  (`KindCounts::tombstones`, and `tombstones` in the Python
  `kind_counts()`), are left out of `about`'s counts and of `export
  --git`, can't be deleted, and are kept by compaction: they're how the
  coming `mnemo merge` tells a deleted record from one that never
  existed. No format change.
- **The first stamp, the test clock, and a clock far ahead** (v0210-1b,
  spec.v0210 step 1b). The manifest records the first stamp a v0.21 build
  wrote in the file (`_mnemo.hlc_since`, set once at the first commit
  that stamps a write, and kept when a keyed write replaces the manifest),
  so a merge can say which deletes it can't know of (those made before
  it, or by an older build; RB-019.1). When a stamp the handle has seen
  runs more than a day ahead of the clock (a copy written where the clock
  ran ahead), new writes still stamp past it, `Mnemo::clock_lead_ms` says
  by how much, and the handle adds a notice once (`Mnemo::notices`); the
  CLI prints it on stderr after a write. Dev-hooks builds can move or
  hold a handle's clock for tests (`__set_hlc_offset_for_testing`,
  `__freeze_hlc_clock_for_testing`, `MNEMO_DEV_HLC_OFFSET_MS`; RB-019.8).

- **`mnemo merge <a> <b> -o <out>`: the merge from a shell** (v0210-3,
  spec.v0210 step 3). It prints what came from each copy, the conflicts
  by kind, the removals, keys deleted in one copy and written in the
  other, renamed tasks and findings, and `after` cycles (`--format json`
  adds the ids), says on stderr when a copy's clock ran more than an hour
  ahead, and exits 1 with the reason when the merge is refused. The output
  opens with the first copy's secret; the second copy takes its own
  (`--b-passphrase`, `--b-key-file`, `MNEMO_B_PASSPHRASE`), else the key
  store's entry for its salt, else the first copy's; when that doesn't
  open it, `merge` asks at a terminal, and the error names the copy
  (RB-020.6). `about` says how many records a merge
  flagged (`merge_conflicts` in its JSON), and `mnemo inspect` tags them
  `merge conflict`, filters them on the memories tab and counts them on
  the about tab, through `Mnemo::merge_conflicts` and `is_merge_conflict`.
  The guide has a section with a tested example, and the Python binding
  has `merge_files(a, b, out, passphrase=..., b_passphrase=...)`, which
  returns the report as a dict. No MCP tool.
- **`Mnemo::merge_files`: merge two diverged copies of one brain into a
  new file** (v0210-2, spec.v0210 step 2, 13.7; the library under
  `mnemo merge`). The inputs are opened read-only with a secret
  each (one brain: the same salt, or the same manifest id, so a rekeyed
  copy merges); the output follows compaction (the first input's secret,
  salt and KDF settings, a new data key, the engine's own cache entries
  only, one snapshot), written to a temp file and linked into place only
  if the name is free; on a filesystem without hard links (exFAT, FAT32,
  some FUSE mounts) it's copied into a file created only if the name is
  free, and a failed copy leaves nothing (REV-017.1 (C), v0210-3b). The
  records move through the rules by value, each input keeping its own copy
  only of the records a later pass compares with, and an unchanged record
  is recognised field by field rather than hashed (REV-017.2, v0210-3b);
  `examples/merge_bench.rs` builds two diverged copies to time it. The rules are a pure function of the two inputs and
  a fixed `now`: deletes first, by id, with no clock (a tombstone, or an
  older build's deleted row, which the output keeps as a tombstone so it
  stays deleted in later merges, RB-020.2); one number per record (the larger of
  `_mnemo.hlc` and `_mnemo.updated_at`); a version that descends from the
  other wins (decision.v0210-ancestry); concurrent edits of a fact keep
  the newer and a conflict copy of each other text; a key slot becomes one
  chain computed from what was written, never from links a merge made
  (decision.v0210-chain-rule): each version after the one it was written
  over, and versions with no written path between them by the stamp each
  was first written with (an older build's by when it was created, to
  the millisecond of its id, RB-020.1; a keyed manifest's slot too), each keeping the link its write
  made (to the version
  before it, or to a deleted one between them); a chain that ended at a
  forgotten version stays ended unless a version written after it is
  kept; elsewhere the merge links the two and marks the later with what
  it was written over (`_mnemo.merge_linked`), and a deleted version's
  tombstone keeps what it was written over (`_mnemo.tombstone_supersedes`);
  a key's conflict flags come from what was written too (REV-017.1):
  when the versions nothing written follows hold different text, each of
  them but the chain's last is flagged, and no other version of the key
  is; essence items, tasks, findings and messages merge their status
  and history (a task's or finding's status is its last change, never a
  note: an input that changed it since they diverged keeps its own, and
  when both did, the later change wins and the record is flagged if they
  ended on different statuses, `_mnemo.merge_status_conflict`;
  decision.v0210-task-status, v0210-4b); two tasks or findings under one name keep both, the later
  renamed `<name>-merge-2` and flagged while the rename stands; a
  thread's forget takes every copy of its turns saved before it, in any
  input, and a turn saved again after it stays; claims and presence come
  from the first input. A version a
  merge makes lists the concurrent versions it combines
  (`_mnemo.merge_heads`, each `[stamp, version, text hash]`), and conflict
  flags and copies follow them (decision.v0210-conflict-flags): an essence
  item, task or finding is flagged while two of them hold different text,
  and a conflict copy goes once the record is edited from the version it
  holds (the report counts it as settled), so a copy of a copy merges like
  any other; a copy kept beside a tombstone of its record stays (RB-020.3),
  and a copy written since the merge that made it, even with its text
  unchanged, is kept as written rather than made again.
  A new write of a flagged essence item, task or finding settles its flag
  at once, unless a merge's rename of it stands (REV-019.1); so does a
  write of a flagged conflict copy, and a new version of a key settles
  the versions a merge flagged before it, marked `_mnemo.merge_settled`,
  which a merge counts as followed by a write and never flags again. A key's
  version forgotten after a merge put it after another keeps that place on
  its tombstone (`_mnemo.tombstone_after`), so the chain stays ended there
  and the version that lost to it keeps its flag; two copies of a key's
  version an older build wrote are one version when they differ only in
  what the chain sets again, and a copy of a version an older build
  marked superseded in place, keeping its hash, never names the merged
  version: the merge names it from what it holds, so the output doesn't
  depend on the order copies are merged in, and merging such a copy even
  with itself names it once, as it gives deleted rows tombstones
  (RB-020.4). Two things a merge can't know from an older build's writes:
  a delete the copy no longer holds as a deleted row, and, after this
  build wrote a key in a copy whose clock ran ahead, that an older build's
  later write of the key came after (decision.v0210-5f-older-builds).
  A new record's `created_at` and its id's time now come from one clock
  read, so they name the same second (a merge reads a deleted version's
  creation from its id; across a second boundary the two could differ),
  and a keyed write keeps that id instead of taking a new one (unless the
  file already has a record with it).
  This build's first edit of a record an older build wrote lists that
  version among the ones before it, and gives it a first stamp from when
  it was created, so an edit in one copy wins with no conflict copy
  (RB-020.5). `merge(a,b)` and
  `merge(b,a)` give the same records, merging an output again with an
  input changes nothing, and three copies, or four with one copied from
  another, merge to the same records in any grouping (property tests, with
  clocks ahead, behind and in the same millisecond). Ancestry reaches back
  8 versions: past that, a merge keeps an extra conflict copy or flag,
  never loses a version. `MergeReport` gives what
  came from each side, conflicts by kind, removals, keys deleted on one
  side and written on the other, renamed tasks and findings, `after`
  cycles, each input's clock lead, the older deletes kept as tombstones,
  the conflict copies settled, each flagged record's key, task slug or
  finding id (`conflict_labels`; the CLI's table lists the first ten
  flagged records) and each input's claims and presence (`local`, which
  the output takes from the first and the merged count leaves out). Refused,
  with the reason and what to do: not one brain (two separate brains,
  not copies of one), different embedders (`mnemo reembed` one copy),
  dimensions or float-vector settings, an input older than format 9 or
  with work a process left unfinished (`mnemo verify --recover`), an
  output that exists or is an input. The guide says how to settle each
  kind of conflict and how to put the merged file in place as the
  project brain. Fixtures written by the published v0.20.2 are in
  `tests/fixtures/v0_20_2/`.
- **`mnemo forget [PATH] <ID>`** (REV-019.1): forget one memory by its
  ULID from the shell, as the MCP `forget` tool does, which is how to
  settle a conflict copy you don't want. An id with no live record is
  refused.
- **`mnemo verify --recover`** (REV-019.2): opens the file read-write
  once first, which finishes a write a process left pending or repairs a
  torn header and changes no record, then verifies.

### Changed

- **Each stamped write names its version, and an in-place rewrite lists
  the ones before it** (v0210-2, decision.v0210-ancestry): `_mnemo.ver`
  (a hash of the version) and `_mnemo.hlc_prev` (the 8 latest earlier
  versions, each `[stamp, version]`), so a merge can tell an edit made in
  one copy from edits made in both. 20 bytes on every stamped record, and
  up to 169 more on one rewritten in place eight times or more (measured
  with the engine's MessagePack encoder). A new write of a record leaves
  out the `_mnemo.merge_heads` a merge put on it. A version is the hash
  of what is stored, its author included; a merge names each output
  version from what it holds once the chains are relinked. A stamp is
  never before the write's own `_mnemo.updated_at`, so a later version's
  number is always the larger. A new record keeps the stamp it was first
  written with (`_mnemo.first_hlc`, 26 bytes), which nothing changes after,
  and a merge orders a key's versions by it however often they were
  rewritten. No format change.
- **A delete no longer frees all of its record's space** (v0210-1). Each
  tombstone costs about as much file as a small fact: measured on a
  384-dimension file after compaction, 1,075 to 1,090 bytes a tombstone
  (a 184-byte record, its vector-column entry and its catalog row),
  against 1,039 to 1,057 bytes for the short facts deleted. `Mnemo::len`
  and `verify` count tombstones, as they count messages and tasks. A
  mass delete's tombstones are written in the commit that frees the
  deleted pages, so they land at the file's tail and the file keeps its
  length; the freed pages are reused by later writes. `mnemo compact`
  gives back the deleted records' space but keeps every tombstone, so a
  delete no longer makes the file smaller, even after a compaction.
- **`Mnemo::kind_counts` takes `&mut self` and returns a `Result`**
  (v0210-1b, RB-019.1). It now counts a coordination record an older
  build's `compact` tagged as a fact as what it is, tombstones included:
  the RB-013.1 scan, which also reads the `working` fact rows now, finds
  them. `about`'s counts stay right after such a compaction. The Python
  `kind_counts()` is unchanged.

### Fixed

- **A key's old version ends when its next one was created** (v0210-4c): a
  keyed write stamped the old version's `_mnemo.invalid_at` from a second
  clock read, which could fall a second after the new version's
  `created_at`; it now takes the new version's `created_at`. A merge always
  writes that time too, rather than keeping an input's own, so files whose
  two times differ (any written before this) merge to the same records in
  every order.
- **`about`'s header says "1 snapshot", "1 fact", "1 turn" and "1
  memory"** (v0210-6b): a count of one took the plural, as in a merged
  file's "1 snapshots".
- **`about` keeps one order for onboarding entries tied on importance and
  creation time** (v0210-4b): entries written in the same second with the
  same importance came out in a different order on each open; they now go
  by id after that.
- **`history_in` stops at a version with no row** (v0210-2): a key whose
  middle version was deleted and then compacted away made it fail
  ("superseded chain references missing id"); it now stops there, as at a
  deleted row.
- **A compaction, re-embed or export whose temp file fails as it's
  created removes it** (v0210-2): a write error while creating the temp
  file left it beside the brain until the next compaction.
- **Snapshot retention's pin cap counts every page a commit frees**
  (v0210-1). The check left out the old free-list run and a rewritten
  key-slot run, so the retained snapshots could pin a page more than the
  cap allowed.

## [0.20.2] — 2026-11-20

Using what's already built. A keyed fact reads back in one call (`mnemo
get --key`, and an MCP `get` tool); the essence render keeps every item
that fits, says how many it cut, renders the same way every time and can
show each item's id; `recall --thread` searches one past session; the
brief after a resume or a compaction shows the session's own essence; a
fact written without a key can be retired (`mnemo supersede`), and `mnemo
stale` lists the old ones; `mnemo stats` prints the MCP tool's numbers;
and `mnemo onboard` lets Claude Code run the wake commands without
asking. No format change. The Swift and Android packages aren't published
in this release: they stay at 0.20.0, which has the same mobile code.

### Added

- **Keyed reads: `mnemo get --key` and an MCP `get` tool** (v0202-1,
  spec.v0202 step 1, G1 and G4). `mnemo get --key <KEY>` prints a keyed
  fact's live version exactly as `get <id>` prints it (table, json or
  jsonl), from the slot `history --key` walks (`--agent`, `--shared`), so
  reading a fact no longer takes `history` and then `get`. It needs no
  path in a repository (`get <PATH> --key <KEY>` for a file), and exits 1
  with a clear message when the key has no live version. The MCP `get`
  tool takes `id` or `key` (exactly one), applies the visibility levels
  as `recall` does (default public and team), and leaves the vector out
  unless `include_vector` is true. The guide's card names it.
- **`essence render --ids`** (v0202-2, spec.v0202 step 2, G7): each item's
  full id after its status (MCP `essence` `op: render` with `ids: true`;
  `Mnemo::essence_with_ids`), so `essence update|resolve|remove` needs no
  `list --format json` scan. The default render has no ids.

- **`recall --thread <ID>`** (v0202-3, spec.v0202 step 3, G3), and
  `thread` on the MCP `recall`: one thread's saved turns, a past session's
  (`claude-code:<session id>`), the same as filtering on `_mnemo.thread`
  and `_mnemo.kind: turn`. The essence render's footer already named
  `recall --thread <id>`, which the CLI didn't have.
- **`Mnemo::essence_own`** (v0202-3, G2): a thread's own essence, without
  the project items a thread render also shows; `None` when the thread has
  none.

- **`mnemo supersede <ID> --by <ID|KEY>`** (v0202-4, spec.v0202 step 4,
  G8) and `Mnemo::supersede`: retire a fact written without a key in
  favour of a newer record, so recall and `about` leave it out as they
  leave out a keyed fact's older versions (`_mnemo.superseded_by`,
  `_mnemo.invalid_at`). It refuses a keyed fact, an engine record and the
  manifest.
- **`mnemo stale` lists old unkeyed episodic facts** (v0202-4, G8): live,
  unkeyed, episodic and over 30 days old (`Mnemo::stale_unkeyed`,
  `UNKEYED_STALE_SECS`), the dated decisions nothing supersedes on its
  own. It doesn't guess which record replaced which: matching key names in
  the text found none in the project brain, and matching their topic
  words found only wrong ones. `about` and the session brief count as
  before.
- **`mnemo stats`** (v0202-4, G9): what the MCP `stats` tool returns, as a
  table or JSON (`mcp::stats_json`, shared by both).

- **`mnemo onboard` allows the wake commands in Claude Code** (v0202-4o,
  spec.v0202 step 5, decision.onboard-allow-rules). In the settings file
  it already writes the hooks to (`.claude/settings.local.json`, or
  `.claude/settings.json` for the project scope), it adds
  `permissions.allow` rules for `mnemo wait`, `inbox` and `ack` and
  `mcp__mnemo__*`, so a session can wait for work and read its inbox
  without a prompt for each. A Bash rule matches the command as written,
  so each command gets one rule per spelling: bare `mnemo`,
  `~/.local/bin/mnemo` (when the binary is under the home directory) and,
  in the local scope only, its absolute path (a project's settings are
  committed). The plan and the terminal view show them, the file's other
  rules and members keep their order, an older mnemo rule is replaced,
  and `onboard --undo` removes only ours. Nothing that writes outside the
  brain is allowed.

### Changed

- **The resume and compaction brief shows the thread's own essence**
  (v0202-3, G2). Since v0.16 the session-start hook added a "This
  session's thread" part on Claude Code's `resume` and `compact`, but it
  rendered the thread scope, which includes the project items, so a
  session with no items of its own got the project essence twice. The
  part now holds only the thread's items, and only when it has some.
- **The compaction note** (Claude Code's PreCompact) names `recall` with
  the session's `thread`, and asks to keep the task's state with
  `essence` `add` in that thread (`state`, `next` or `open`), so it comes
  back after compaction. No hook calls a model.

### Fixed

- **The essence render no longer drops items silently** (v0202-2, G10).
  Each section had a fixed share of the budget and passed nothing on, so
  a render well under its budget could leave out some of a section's
  items, with no word of the rest. A render that fits now shows
  every item. One that doesn't gives each section its share plus what the
  sections before it left unused, and a section that's still cut ends with
  `- +N more (essence render --budget <bytes>)`, as the timeline folds.
- **The essence render is deterministic** (v0202-2, G10): items written in
  the same second sorted by catalog order, which changed between opens, so
  two renders of one brain could differ (and so could which item was cut).
  They now sort by id after time, here and in a continued thread's prelude.

## [0.20.1] — 2026-11-20

A wake signal from the brain, and smaller MCP results. `mnemo wait`
blocks until the brain has work that may wake its agent, prints the ids
and exits, so a Claude Code or Google Antigravity session that runs it in
the background is woken even while idle. The MCP tools that return
memories leave out each one's vector unless asked, which cuts a 10-hit
recall from about 119 KB to 21 KB. There's no format change. The mobile
packages aren't published in this release: they stay at 0.20.0, which
has the same mobile code.

### Added

- **`mnemo wait`** (v0201-1, spec.v0201-wait, after RB-017): one wake
  signal from the brain for every editor. It exits 0 when something may
  wake its agent (a pre-approved task for its role, or a message to it by
  id), marks it delivered and prints the ids, senders and task names,
  never a message's text (`--json` for one object). Run as a background
  command in Claude Code or Google Antigravity, its exit starts a turn in
  an idle session; start it again after every exit 0. It checks the
  file's first page once a second, holding no handle or lock between
  checks, and opens the file only when that changed. A locked brain keeps
  it waiting. A newer `mnemo wait` for the same agent retires the older
  one (exit 4), as does the end of the process that started it (Unix).
  Exit 1 when it can't wait (no agent, `MNEMO_WAKE=off`, no usable key,
  an old format, a refused folder, a missing file), 3 after `--timeout`.
  The wake-up limits are the Stop hook's: up to 12 an hour per agent, at
  least 60 s apart, and `mnemo wake pause` stops them all. Delivery is at
  most once. Codex, Cursor, VS Code and Devin Desktop cap a foreground
  command too tightly for it, so they aren't woken while idle yet (the
  guide says so for each).
- **`Mnemo::wake_items` and `Mnemo::may_wake`** (RB-017.1, RB-017.4):
  `wake_items` is `wake` returning the tasks and messages it marked
  delivered (`WakeItems`), and `wake` is now a wrapper over it, with the
  same signature and behaviour. `may_wake` reads the same candidates
  without the guardrails, on a read-only handle, so an idle check shares
  the lock.

### Changed

- **MCP tools leave vectors out by default** (v0201-2,
  status.mcp-recall-vectors). `recall`, `history`, `about` and `list` no
  longer return each memory's `vector` unless the call passes
  `include_vector: true` (`list` still takes its older name,
  `include_vectors`). A recall of 10 hits on the project brain (384-wide)
  went from 119,181 bytes to 21,336. `max_bytes` caps only `content`, so it
  didn't help. **Callers that read vectors from these tools must pass
  `include_vector: true`.** The CLI and the library are unchanged.

## [0.20.0] — 2026-11-19

Shared access gets faster and becomes the MCP server's default. A shared
handle now catches up with another process's commit by reading only what
changed, keeping its vector column, page cache and index, instead of
reloading the file: about 0.4 ms at 10K memories and 0.8 ms at 100K. It
never trusts what it holds when an older copy of the file was restored
in place. `mnemo serve --mcp` is shared by default (`--exclusive` keeps
the old lifetime lock). A batch commit with a big run makes one fsync
fewer, and a flush retried after a failed commit write leaves a sound
file. Releases now carry an MCP bundle for the official MCP registry. The
mobile packages are published at 0.20.0. There's no format change.

### Added

- **A terminal demo** (v0200-d4): `docs/img/demo.gif`, 32 seconds, with
  Claude Code saving a keyed decision and Cursor recalling and refining it
  in the same encrypted file. It's recorded with VHS from
  `docs/demo/demo.tape` by the `demo` workflow, against that commit's
  `mnemo` and a throwaway brain, and re-recorded with each release
  (RELEASING.md).
- **An MCP bundle for the official MCP registry** (v0200-d3). Each release
  now carries `mnemo-vX.Y.Z.mcpb`, the five CLI binaries with a launcher
  that picks this machine's, running `mnemo serve --mcp --shared` on the
  brain the user picks (and its passphrase, or none when the key is in
  the keychain), and the registry's `server.json` with the bundle's
  SHA-256, for `io.github.toarchkumar/mnemo`. The release workflow builds
  both, checks them with the registry's own tools (`mcpb validate`,
  `mcp-publisher validate`) in a job of their own, and attests them like
  the binaries (`gh attestation verify`); publishing to the registry is a maintainer's
  step after the tag (RELEASING.md).

### Changed

- **The crates.io and PyPI listings describe MNemo plainly** (v0200-d2):
  "Shared memory for your coding agents, in one encrypted file", with
  keywords people search for (`mcp`, `agent-memory`, `encryption`,
  `vector-search`, `embedded-database`), the `database-implementations`
  and `development-tools` categories, and PyPI classifiers for the topic,
  the status and the operating systems, plus Documentation, Changelog and
  Issues links.
- **`mnemo serve --mcp` is shared by default** (12.4 step 8). A bare
  `serve --mcp` holds no lock between tool calls, as `--shared` did since
  v0.14, so several servers, the CLI and Python can use one brain.
  `--shared` is still accepted. **`--exclusive`** keeps the old behaviour,
  holding the file's lock for the server's whole life. `mnemo onboard` and
  `mnemo mcp install` already wrote `--shared`, so only configs written by
  hand change. Shared mode refuses a network or synced folder: pass
  `--allow-network-fs` to use it anyway, or `--exclusive`. A shared server
  started with `MNEMO_AGENT` writes that agent's presence record, as
  `--shared` did. The library's `serve_stdio_*` functions are unchanged.
  **Update every `mnemo` on the machine before you rely on shared mode:**
  every CLI, the `mnemo-engine` wheel in every virtualenv, and any app
  built on an older binding. A `mnemo compact` from before v0.14 releases
  its lock before it renames, so a shared write in that gap is lost; the
  writer reports it (`ReplacedDuringWrite`) and never acknowledges it.
- **A shared handle catches up with another process's commit instead of
  reloading** (12.4 step 6, `docs/design/catch-up.md`). It reads only the
  catalog and index deltas newer than its own transaction, applies them,
  and keeps its vector column, its page cache and its loaded ANN index.
  After a one-memory commit by another handle, the next call's catch-up
  takes about 0.4 ms at 10K and 0.8 ms at 100K (p50), from 3.6 and
  30.8 ms. A recall as the first call after the commit takes about 11 ms
  at 10K and 8 ms at 100K, from 11.7 and 64.6 ms. When it can't apply the
  deltas (a new catalog base about every 65 commits, moved rows, another
  file, a refused or half-applied write), it reloads as before. A reload
  of the same file now keeps the old state's vector column for the rows
  whose vectors didn't move. That reload is about 10 ms slower than
  v0.19.1's at 100K (38 ms p50, from 28), and the physical footprint over
  700 commits by another handle at 100K stays at 225 to 272 MB, where
  v0.19.1's reached 1.1 to 1.4 GB. Measured on an Apple M1 Pro; the
  design note's "As built" section has the runs, their load, and the
  targets met and missed.
- **A catch-up never trusts held state across a copy restored in place**
  (v0200-3r). An older copy of the file written over it in place keeps
  its identity and key, and its next commits can reuse the page numbers
  and generations the handle holds. Before it builds on what it holds,
  the handle now checks that the file's transaction didn't go back and
  that the runs it keeps still have, on disk, the page nonces it read.
  Otherwise it reloads in full, with a fresh page cache. No format change.
  The check's cost was within the noise of the catch-up. It assumes the
  copy replaced the whole file, as `cp` and a snapshot rollback do; a copy
  written over the start of the file without cutting it isn't caught, so
  restore a copy by replacing the file (RB-016.3, in `docs/shared-mode.md`
  and `docs/design/catch-up.md` 8a).
- **The page cache is keyed by page and generation.** A hit needs the
  generation the pointer expects, so a page another process freed and
  reused is never served from the cache. This is what lets a shared
  handle keep its cache across a catch-up.
- **The vector column leaves room for an eighth more rows**, mapped
  lazily, so later commits grow it in place instead of copying it.

- **A batch commit with a big run makes 3 fsyncs, from 4** (PERF-2 3f).
  One fsync before the WAL commit now makes both the data pages and the
  runs too big for the WAL durable, where each had its own. It stays apart
  from the commit's own fsync. Every other commit makes 3, as before. A
  commit that fails before the WAL commit, that fsync included, puts the
  handle's header and free list back, so retrying it on the same handle
  commits over the stored state.

### Fixed

- **A flush retried after a failed commit write no longer damages the
  file.** On a handle that isn't shared, a flush that failed at the WAL
  commit or during the checkpoint and was then retried on the same handle
  returned `Ok`, but the file then failed to open (`PageAuthFailed`): the
  retry's catalog delta linked to the failed attempt's run, which was never
  written. Now, after such a failure, the handle knows it can't tell
  whether that commit is in the file, so every later flush on it, and
  `close`, returns `MaybeStored`.
  Reopen the file: the open finishes the commit or drops it, then check
  whether the write is there. A flush that fails before the commit point is
  still retried on the same handle. Shared handles weren't affected: they
  reload after such a failure. v0.19.1 has the bug.
- **The Swift and Kotlin stores recover from that refusal** (RB-016.3,
  found in this release's review, never released). The mobile binding
  reported `MaybeStored` as `Io` and kept the handle, so after one such
  failure every write and `close()` failed, for the rest of the process on
  Android and until the app next went to the background on iOS. It's now
  its own error, `MaybeStored` (retryable), and a call refused with it,
  `close()` included, drops the binding's handle without flushing. The
  stores report it for the call that failed and reopen the file on the next
  call; the open finishes the commit or drops it. `MnemoError` (the Swift
  enum, the Kotlin sealed class `MnemoException`) has a new case,
  `MaybeStored`, so an app with an exhaustive `switch` or `when` over it
  needs a branch for it.
- **A flush retried after a failed barrier fsync writes its data pages
  again** (RB-016.1, found in this release's review, never released).
  With the one-fsync barrier above, the pages were counted as clean once
  written, so a retry on the same handle only synced again. After a
  failed fsync the OS may have dropped those writes, and a later fsync
  can still succeed, so the retry could commit a file it couldn't read,
  earlier memories included. The pages now stay pinned in the cache until
  a sync covers them, and a failed sync puts them back on the next
  flush's list, as v0.19.1 did; a batch commit still makes 3 fsyncs. A
  retried flush also seals its runs under a new generation (RB-016.2),
  which adds one small header-only commit to a retry after a failed
  barrier.

## [0.19.1] — 2026-11-18

A patch for a damaged ANN index. The index is derived data, so a run that
doesn't decrypt or decode now loads as no index: recall scans every memory,
the handle says so once, and its next write rebuilds the index. An I/O
error while the index loads is retried by the next call. `verify_index`
reads the index from disk. There's no format change. The mobile packages
aren't published in this release: they stay at 0.19.0, which has the same
mobile code.

### Fixed

- **A damaged ANN index no longer fails recall** (RB-015.1). The index is
  derived data, so a run that doesn't decrypt or decode now loads as no
  index, as an unknown layout already did: recall scans every memory and
  gets the right answer, the handle says so once (`notices()`; the CLI and
  `mnemo mcp` print it), and the handle's next commit that writes rebuilds
  the index. Before, the first recall on each handle failed with
  `PageAuthFailed` naming an index page, later recalls on the same handle
  went exact without a word, and a write that had to load the index failed.
  Not new in v0.19: v0.18 did the same.
- **An I/O error while the index loads is retried by the handle's next
  call**, which loads the index, instead of that handle recalling exactly
  from then on without a word.
- **`mnemo index --rebuild` (and `--drop`) on a fresh handle frees the old
  index's delta runs.** A rebuild that didn't load the index first left
  them allocated until the next compaction.
- **The inspector's `#tab` links** open a tab only for its own names, so
  `#__proto__` or `#toString` no longer leaves the page with no tab
  (RB-015.2).

### Added

- **`Mnemo::verify_index`** (and `verify_index()` in Python) reads the
  persisted index and its delta runs from disk, apart from the records:
  `IndexCheck::None`, `Ok { vectors, delta_runs }`, `UnknownLayout` or
  `Damaged`. `mnemo verify` prints it on its own line.
- **A fuzz target for the index's layout-2 decoder**, `fuzz_index_layout2`,
  in CI's fuzz smoke and the weekly run, from noise and from edits to a
  valid run (RB-015.2).

### Changed

- CI's `compat (v0.18.1)` job also has the old build recall and import on a
  20,100-note file before its own `index` (RB-015.2).

## [0.19.0] — 2026-11-18

A faster first search after opening (PERF-2): 11.5 ms at 100K memories,
from 116 to 118 ms, and 4.2 ms at 10K, from 9.2 to 10.4 ms, with the ANN
index stored in a new layout behind the existing layout byte. There's no
format bump. The inspector gets a date range, and the coordination and
findings types become `#[non_exhaustive]`. The mobile packages publish at
0.19.0, as every minor version does: their bindings are unchanged since
0.18.0, over this release's engine.

### Added

- **A date range in `mnemo inspect`** (the user's request): From and To
  dates, inclusive, in the viewer's local time, on the Memories, Findings
  and Tasks tabs. Either may be left empty. Memories and findings are
  filtered by when they were made; tasks by when they were added or last
  changed (a choice on the tab). It combines with the other filters, and
  the counts follow it. The server filters (`since` and `until`, in unix
  seconds, on `/api/memories`, `/api/findings` and `/api/tasks`), and a
  malformed value is a 400.
- **A link can open a tab of the inspector** (`#findings`, `#tasks`, …),
  and the address follows the tab you pick.
- `docs/img/inspect-findings.png`, the Findings tab on a synthetic demo
  brain, and `test/scripts/inspect_screenshot.sh`, which retakes it
  (`examples/inspect_demo_brain.rs` builds the brain).

### Changed

- **A faster first search after opening** (PERF-2). Measured on an M1
  Pro, release build, 384 dimensions (`test/scripts/perf_v0.19.0.json`):
  - first recall on a fresh handle at 100K memories (with the ANN
    index): **11.5 ms**, from 116 to 118 ms in v0.18.1;
  - at 10K (exact scan, no index): **4.2 ms**, from 9.2 to 10.4 ms;
  - opening a 100K file: 25.7 ms, from 30.2 ms;
  - with decryption on one thread (a phone with no spare cores): 17.7 ms
    at 100K and 8.2 ms at 10K;
  - warm recall is unchanged: 2.3 ms at 10K, 2.4 ms at 100K.
- **How:**
  - **The ANN index is stored in layout 2:** flat, partition-major arrays
    behind the v9 index run's layout byte, so loading it is a copy per
    section instead of a msgpack decode per element. At 100K the decode
    went from 70.8 ms to 0.7 ms, and the run from 17.3 MB to 12.1 MB.
  - Large page runs and the vector column are read with one positioned
    read per run of adjacent pages, and decrypted in place on several
    threads.
  - The index's `id -> partition` map is built only when a write needs
    it.
  - The file format is still v9.
- **Mixed versions:**
  - v0.19 still reads a layout-1 index, and writes layout 2 with its next
    base run.
  - v0.18 and older read a layout-2 index as no index, so they recall
    exactly, with the right results and no error, but slower on a large
    file.
  - Their writes are picked up by v0.19's next load.
  - Upgrade every session's `mnemo` together on a brain with 20,000 facts
    or more.
- `examples/ann_defaults_v0_6_0` runs on v9 (it skips, and labels, the
  tiers below 20,000 facts, which have no index) and writes a file only
  with `--out`.
- **Rust: the coordination and findings types are `#[non_exhaustive]`,**
  so later fields aren't breaking changes: `TaskSpec`, `Task`,
  `TaskTaken`, `TaskClaim`, `NewWork`, `Message`, `Claim`, `Presence`,
  `Stale`, `KindCounts`, `FindingSpec`, `Finding` and `FindingFilter`.
  What this means for code outside the crate:
  - It can't build them with a struct expression, not even with
    `..Default::default()`. Start from a constructor or `Default` and set
    the fields:
    ```rust
    let mut spec = TaskSpec::new("Fix it"); // or TaskSpec::default()
    spec.role = Some("worker".into());
    let mut f = FindingSpec::new("RB-1.1", "PERF", "LOW", "Slow");
    f.body = "Why it matters.".into();
    let mut filter = FindingFilter::default();
    filter.status = Some("open".into());
    ```
  - `TaskSpec::new(title)` and `FindingSpec::new(id, category, priority,
    title)` are new. `Message` and `Claim` now implement `Default` (for
    tests that build one).
  - A pattern that destructures one needs a trailing `..`
    (`let Task { slug, status, .. } = task;`). Reading fields is
    unchanged.

## [0.18.1] — 2026-11-17

A patch so a person can watch the agents' work in the browser: the
inspector shows the review findings and the tasks. Tasks also get refs,
and the brain's backup leaves out a task that refs a security finding
until it's verified. There's no format change. The mobile packages aren't
published in this release: they stay at 0.18.0, which has the same mobile
code.

### Added

- **The inspector shows review findings and tasks** (`mnemo inspect`,
  INSPECT-COORD). A Findings tab: a table ordered by id, a count by
  status, filters for status, category and priority, and each finding's
  body, refs, triage, verification and status history. An unverified
  `SECURITY` finding is shown, marked "private until verified" (the page
  is loopback-only and the owner's). A Tasks tab: status, owner, the role
  it's for, what it waits for and its last change, filtered by status,
  with the body and history. Two new read-only routes, `/api/findings` and
  `/api/tasks`, built when the file is read; the inspector still serves
  only `GET`, holds no handle between requests and writes nothing.
- **Tasks have refs:** what a task is about, such as a review finding's
  id, a file or a PR. `mnemo task add --ref <id>` (repeatable), the MCP
  `task` tool's `refs`, and Python's `task_add(..., refs=[...])`; `task
  get` and the JSON of `get` and `list` show them. They're kept under a
  reserved metadata key, with no format change.
- **`mnemo export --git` leaves out a task whose refs name a `SECURITY`
  finding that isn't verified** (an id written with leading zeros names
  the same finding). The task comes back once the finding is verified. A
  ref to an id the brain doesn't have hides nothing.

### Changed

- **Rust:** `TaskSpec` and `Task` have a new field, `refs`. Code that
  builds a `TaskSpec` with `..Default::default()` is unaffected; a full
  struct literal or a pattern on `Task` needs the field.

## [0.18.0] — 2026-11-17

Review findings become records in the brain, beside tasks and messages,
and `mnemo export --git` becomes the brain's backup, with the findings and
the project essence. There's no format change. The mobile packages publish
at 0.18.0, as every minor version does: their bindings are unchanged
since 0.17.0, over this release's engine.

### Added

- **Review findings as records.** A Reviewer adds a finding under an id it
  gives (`RB-014.1`), with a category, a priority, a one-line title, a
  body and refs; the Planner triages it (accepted, deferred, rejected or
  needs-user, with why); a Reviewer verifies it against a commit or a tag.
  Each is one record, changed in place with its history, and kept out of
  recall like tasks and messages. A finding changes only by triage and
  verification: `update`, `delete` (the MCP `forget`) and `essence remove`
  refuse its record, and a wrong one is rejected. An id is unique by its
  prefix and numbers (`RB-0900.1` is `RB-900.1`), adding one needs an
  agent, and the JSON output carries its `record_id`.
- **A `SECURITY` finding stays `private` until it's verified,** and it's
  verified only against a published release tag (`v0.18.0`), so verified
  means shipped. A v0.17 build, which reads a finding as a fact, then
  leaves an unverified one out of its `export --git`, `list` and recall. `mnemo finding add|triage|verify|list|get`
  (`list` filters by status, batch, category and priority, ordered by id),
  the MCP `finding` tool and Python's `finding_*` and `findings()`. A
  Planner's per-turn line says "N findings wait for triage", and its brief
  lists them.
- **`mnemo export --git` is the brain's backup.** It writes the findings
  (every status, in their id's order) after the tasks, then the project
  essence: its open items by section, then the ones resolved in the last
  30 days. It never writes a `SECURITY` finding until it's `verified`,
  since the backup may be public. It leaves out a thread's essence (one
  session's working state), and still never writes saved turns, private
  records, messages, claims or presence. Two exports of an unchanged
  brain are byte-equal. The Markdown header says the file is the backup
  and names the build that wrote it (`written by mnemo 0.18.0`), and the
  stderr note says to read the diff before committing. This repository
  commits its brain's export as `docs/brain.md` at each release.

### Changed

- **Rust:** `NewWork` has a new field, `findings`, and
  `COORDINATION_KINDS` has five kinds, with `finding`. Code that builds a
  `NewWork` with `..Default::default()` is unaffected.
- **Upgrade every session's `mnemo` together:** a v0.17 build sees a
  finding as an ordinary fact (in its recall, `list` and `export`).
- **`mnemo export --git` leaves out a thread's essence items,** which
  v0.17 wrote among the other records. The plain export keeps them.
- **`essence remove` refuses a record that isn't an essence item,** as
  `essence update` and `essence resolve` already did.

## [0.17.2] — 2026-11-17

A patch from this project's first run of agents coordinating through their
own brain: a task's creator hears when it's ready, a session shows as
present from its start, the model's download retries what may pass, and
smaller fixes. There's no format change. The mobile packages aren't
published in this release: they stay at 0.17.0, which has the same mobile
code.

### Added

- **A task you added tells you when it's `ready` for your `done`.** The
  per-turn line says "1 task ready for your `done`. Call `task` with
  `list`, then `update --status done`." once, and the brief's "Your work"
  lists your tasks that wait for it. It's shown per agent (a new reserved
  key, `_mnemo.ready_seen_by`), and it never wakes a session: it waits for
  your review.
- **`cache` takes no path in a git repository,** as `get` does: `mnemo
  cache get --ns llm --key k` uses this project's brain.
- **`mnemo://about` shows the counts,** as `mnemo about`'s header does:
  memories, facts, saved turns, essence and coordination records. The MCP
  `about` tool is unchanged.
- **A named MCP server is present from its start.** `serve --mcp --shared`
  with `MNEMO_AGENT` writes its presence record when it starts, so `claim
  who` shows the session alive before its first write. A busy brain is a
  note on stderr, never a failed start.
- **The built-in model's download tries again** after a reset or cut
  connection, a timeout or a server error (5xx): twice more, 1 s and then
  4 s later, with a line on stderr each time. A refused connection, a 4xx,
  or a file whose size or SHA-256 doesn't match the pin isn't tried again,
  and the hooks still never download.

### Changed

- **Rust: `NewWork` has a new field, `ready_for_done`.** Code that builds
  one with `..Default::default()` is unaffected.
- **`mnemo onboard` at a terminal** prints its last line, the guide's
  pointer, as plain text, without Markdown backticks.
- **The MCP `claim` tool's `who`: `alive` is now `"yes"`, `"no"` or
  `"unknown"`**, as in `mnemo claim who --format json`. It was `true`,
  `false` or `"unknown"`.
- **The first coordination lookup on a handle reads less.** Finding the
  messages, tasks and claims an older `mnemo` re-tagged as facts now
  decrypts only the rows that carry a coordination record's vector, not
  every dated fact: on a brain of 10,000 dated facts it took 8.5 ms here,
  from 17.1 ms.

## [0.17.1] — 2026-11-16

A patch: `mnemo onboard` reads clearly at a terminal, and the keychain
question macOS asks after an upgrade is explained. There's no format or
behaviour change. The mobile packages aren't published in this release:
they stay at 0.17.0, which has the same mobile code.

**Upgrading on macOS:** the first time a new `mnemo` reads a brain's key,
macOS asks whether it may use the keychain item. It ties the item to the
program that reads it, and each release is a new program to it. Run `mnemo
info` in a terminal once after upgrading, and choose **Always Allow**:
"Allow" asks again on every run, and the hooks and the MCP server can't
answer the question.

### Changed

- **`mnemo onboard` at a terminal** reports each item on one line, tagged
  as a boot log tags its lines: `[  OK   ]`, `[ ADDED ]`, `[UPDATED]`,
  `[REMOVED]`, `[ WARN  ]`, `[FAILED ]` or `[SKIPPED]`, then the part
  (Brain, Model, Claude Code, Cursor, Git) and what it is, with its file
  in brackets. A tag says what happened, so before a write `onboard` shows
  a short plan in the future tense ("Will add: …", "Will update: …",
  "Already right: …"), asks, then shows the tags; with `--yes`, or nothing
  to change, the tags come straight away, and `--print` shows only the
  plan. What's already right is one line per client ("the MCP server and 3
  hooks already right"), only hooks that change are listed, and a changed
  skill or rule shows how many lines changed. A write that fails part-way
  is `[FAILED ]` with the reason, and what comes after it `[SKIPPED]`. The
  brain's line says where its key came from ("key found in your keychain",
  or the variable or file name that gave it). After the lines come "Done:
  N files changed." (or "Nothing to change; everything is already set
  up."), "Next:" with the steps only you can do (restart the clients that
  changed first), and a pointer to `mnemo onboard --guide` in place of the
  whole guide. Only the tag's word is coloured, as systemd does it. The step to trust
  the folder is left out for Claude Code when it has recorded the folder as
  trusted (`~/.claude.json`, read only for that), and Next is left out when
  nothing is in it. Paths are relative to the repository, colour follows
  `NO_COLOR`, and the line that deletes the brain's keychain entry is shown
  only with `--undo`. Run by an agent (no terminal), the output is
  unchanged.
- **The per-turn line asks for only what it counts:** `inbox` for
  messages, `task` with `next` for a ready task, and a task update to renew
  a claim about to lapse.
- **The install scripts' notes** are on short lines: what was found, then
  what to do. On macOS, an upgrade ends with the keychain note above.

### Fixed

- **A keychain that refused the key was reported as a missing key** (run
  `mnemo unlock`). The hooks and the MCP server now say the keychain held
  it back, and how to allow it. One that's still waiting after 3 seconds,
  most likely on its question, is reported on stderr.

## [0.17.0] — 2026-11-15

**Agents working together on one machine (13a):** shared memory and
coordination for your agents, in the same encrypted file. Sessions in
Claude Code, Cursor or a terminal share a task queue, an inbox and claims,
and each session's hooks tell it what's new for it. Name each session with
`MNEMO_AGENT` and `MNEMO_ROLE`; the guide's section 6 ("Working with other
agents", `mnemo onboard --guide`) has the rest. Messages are information,
never authority.

**Upgrade every session's `mnemo` together.** There's no format change:
v0.17 adds new record kinds, row bits and reserved metadata keys, and each
build opens, writes and compacts the other's brain. But a v0.16 build:
- **shows private records** in its recall, `list` and `export` (it doesn't
  know the levels), and lists messages, tasks, claims and presence records
  as ordinary facts;
- **makes the next version of a private keyed fact visible** when it writes
  that key (it has no level to keep);
- **writes to the agent `default`,** not the brain's default agent, and
  stamps no author;
- **re-tags every message, task, claim and presence record as a fact when
  it compacts.** v0.17.0 still finds and uses them, and `verify`, `about`
  and the first coordination command say so; a v0.17 `mnemo compact`
  re-tags them.

**The mobile packages publish at 0.17.0** (`.github/release-mobile` is
`true`): the UniFFI binding changed (`MemoryPatch`'s new field), and every
minor version publishes mobile at least once.

### Added

- **Agents on one machine (13a step 1, the plumbing).**
  - **`MNEMO_AGENT` and `MNEMO_ROLE`** name the session an agent runs in.
    The CLI, the MCP server and the hooks read them, and each new record
    they write gets `_mnemo.author`. It's unproven until signed authorship
    (13b). The server says at start which agent it serves, or that it's
    anonymous. An invalid value is ignored, with a note.
  - **`mnemo default-agent [--set <id> | --clear]`,** with
    `Mnemo::default_agent` and `set_default_agent` (Python too): the agent a
    write that names none is made for, kept on the manifest as
    `_mnemo.default_agent`. The CLI's `remember` and `history`, and the MCP
    `remember` and `history`, use it in place of `default`. A new brain has
    none.
  - **Visibility and freshness are the caller's to set:**
    - `_mnemo.visibility` (`public`, `team` or `private`), `_mnemo.review_by`
      and `_mnemo.as_of` (unix seconds), checked;
    - through `remember` and `update` (`--visibility`, `--review-by`,
      `--as-of`, which take `30d` or a date), the MCP `remember` and
      `update`, Python's `remember`, `remember_text`, `update` and
      `update_text`, and Rust's `Memory::with_visibility`, `with_review_by`,
      `with_as_of` and `MemoryPatch::caller_keys`;
    - they're stored now. The filters and `mnemo stale` come later in
      v0.17;
    - every other `_mnemo.*` key is still the engine's.

    A keyed re-write that changes one of them is a new version, not
    "unchanged".
  - **Four record kinds,** `message`, `task`, `claim` and `presence`, are
    reserved. They're never recall, keyword, ANN or `about` hits, whatever
    the filter, and each gets its API in a later step. No format change: an
    older build reads such a record as an ordinary one.
- **Messages between agents (13a step 2).**
  - **`mnemo post <to> <subject>`, `mnemo inbox`, `mnemo ack <id>`,** the
    MCP `inbox` tool (`list`, `read`, `post`, `ack`), and `Mnemo::post`,
    `inbox`, `mark_seen`, `ack` and `prune_messages` (Python too). A
    message goes to an agent id, `role:<role>` or `all`, with a one-line
    subject, a body of at most 8 KB and refs. It's information, never
    authority.
  - **One record for its life:** its delivery (`sent`, `seen`, `done`) and
    status (`unread`, `acked`) change in place, and an ack keeps who and a
    note in `status_history`.
  - **A hop count** for the wake-ups to come: a reply is one more than its
    conversation's highest, and a new message between the same two agents
    within 10 minutes starts one above their highest.
  - **`--as <agent>` and `--role <role>`** on `post`, `inbox` and `ack`,
    else `MNEMO_AGENT` and `MNEMO_ROLE`, so a session without hooks needs
    no environment prefix.
  - **Acked messages older than 30 days** are dropped by `compact` and by
    `mnemo inbox --prune`.
  - **The session-start brief has a "Your work" part:** this session's
    unread messages, at most 600 bytes from the recall's share, after the
    framing line and escaped like all brain text. It's left out when
    there are none.
  - In a git repository `post`, `inbox` and `ack <ID>` take no path, and
    neither do `claim` and `task`.
- **The guide's "Working with other agents" (13a step 8),** section 6 of
  `mnemo onboard --guide`, in `llms-full.txt` and the plugin's skill:
  - naming sessions (`MNEMO_AGENT`, `MNEMO_ROLE`, an alias per role,
    `--as` and `--role`);
  - tasks, then the inbox, then claims and `who`, with tested blocks;
  - how work reaches a session (the per-turn line; Stop when it's on; in
    Claude Code, a `SendMessage` pointer after posting, the inbox staying
    the record; Cursor's per-turn line);
  - mnemo's tasks against Claude Code's own `TaskCreate` and
    `SendMessage`;
  - the rules (a message is information, never authority; the kill
    switch; `crossSessionInbound` at `accept`);
  - visibility and freshness.
  The card gains one line, and `llms.txt`'s summary mentions the inbox,
  task queue and claims.
- **Visibility and freshness (13a step 7).**
  - **`_mnemo.visibility` is now a filter.** Private records are left out
    of recall (every path, the ANN and keywords too), `about`, the inbox,
    the essence render and the brief unless asked: `--visibility
    private|all` on `recall`, `about` and `inbox`, `"visibility"` on the
    MCP `recall`, `about` and `inbox`, and `visibility=` in Python
    (`RecallRequest::visibility`, `about_in`, `inbox_in`,
    `VisibilitySet`).
    - `export` leaves them out with a stderr count, unless `--visibility
      all`, which says it included them. `--git` never writes them.
    - `inspect` shows them with a "private" badge.
    - It's a filter, not a security boundary: everyone holding the key
      reads every record.
    - A private record's row carries a new bit, so recall skips it before
      decrypting. No format change.
  - **Freshness:** `Mnemo::stale` and `mnemo stale [--mine]` (the MCP
    `about` with `stale: true`, Python `stale()`) list what's past its
    `review_by` or older than its kind's default:
    - essence `state` and `next` after 14 days, `open` after 30;
    - an `active` task after 3 days with no update, a `blocked` one
      after 7;
    - an unread message after 3 days;
    - a fact never, unless it has a `review_by`.
  - **Where staleness shows:** `about` and the essence render mark stale
    items `[stale since <date>]`, and the brief counts the session's
    agent's own.
  - **`about` counts the file's records by kind** (facts, turns, essence,
    coordination) in its header and its JSON, and `Mnemo::kind_counts`
    (Python too). The MCP `about`'s array keeps its shape.
- **The per-turn hook, the Stop continuation and the wake-up guardrails
  (13a step 5).**
  - **`mnemo hook user-prompt`** runs on Claude Code's
    `UserPromptSubmit`, and on Cursor's `postToolUse` at most once a
    minute per session.
    - **What it shows:** what's new for the session's `MNEMO_AGENT` and
      `MNEMO_ROLE`: unread messages, tasks ready for the role, and its
      task claims lapsing within 15 minutes. It comes after the framing
      line, escaped, at most 600 bytes.
    - **Then it marks them seen,** so the next turn is quiet. A failed
      mark never stops the print.
    - **An unchanged turn reads only page 0:** a per-session stamp in the
      sidecar directory keeps the file's seal, so there's no keychain
      read and no open. Finding the brain doesn't run git either, unless
      git's discovery variables or a bare repository on the way up would
      make git answer differently.
    - **The cost:** 3.4 ms median on an 11,000-record brain, against
      `mnemo --version`'s 3.3 to 4.1 ms. Without the stamp it was 22.8
      ms with a key file.
  - **`mnemo hook stop`**, the Stop continuation, is off by default.
    `onboard --wake stop` writes it, and `--wake off` removes it.
    - It keeps an agent going only for a pre-approved task for its role
      or a message to it by id.
    - It's never twice in a row (`stop_hook_active`, Cursor's
      `loop_count`), and never with `MNEMO_WAKE=off`.
    - Its reason is fixed text and counts, never brain content.
  - **The guardrails,** in `Mnemo::wake`, the one place that marks an
    item `delivered`:
    - 12 wake-ups per agent an hour, 60 s apart;
    - none for a burst of 8 messages between two agents in 10 minutes;
    - none for an explicit reply past 8 hops;
    - and the kill switch: `mnemo wake pause|resume|status`, kept on the
      manifest. `status` also shows the `crossSessionInbound` settings it
      finds.
  - `Mnemo::new_work`, `mark_shown`, `wake`, `wake_paused`,
    `set_wake_paused` and `file_stamp`, and `sidecar_notes`.
  - **`onboard`** writes the per-turn hook for both clients, and the
    Claude Code plugin's `hooks.json` has it too.
- **Tasks (13a step 4): the work queue agents share.**
  - **`mnemo task add|next|update|list|get`,** the MCP `task` tool
    (listed before `inbox` and `claim`), and `Mnemo::task_add`,
    `task_next`, `task_update`, `tasks`, `task` and `ready_tasks`
    (Python too).
  - **A task:** a title and body, a role that may take it, `after`
    (slugs it waits for) and `pre_approved`. It's one record for its
    life, changed in place, with its changes in `status_history`.
  - **`next` takes the oldest `queued` task for a role** whose `after`
    tasks are all `done`, claims `task:<slug>` for 2 hours, and sets
    `active` and the owner. Failing that, it takes back an `active` or
    `blocked` task whose owner's claim lapsed, naming the old owner in
    the history. A caller's own lapsed task comes back to it first.
  - **`update`:** the owner moves the task to `ready`, `blocked`,
    `queued` (handing it back, from `active` or `blocked`; new since
    12.7's table) or `active` again, and may add notes, each renewing its
    claim.
    - **The update returns the claim the owner now holds** (its token and
      expiry). After a lapse nobody acted on, the owner carries on and
      takes the claim again with a new token, with or without its old
      token.
    - An owner whose task was taken back gets `lost`, so a worker that
      wakes up late can't overwrite the new owner's work. A token that
      isn't the claim's is `lost` too, and says so.
    - `ready → done` is the creator's call, unless the task is
      `pre_approved`.
    - Anyone may requeue a task whose claim has lapsed.
    - **A re-add of a `done` slug is refused,** with a free slug to use,
      and only a task's creator changes its title, body, role, `after` or
      `pre_approved`. An `after` that closes a cycle is refused.
  - **Seen per agent:** a message to a role or `all`, and a role's ready
    task, stay new on each agent's per-turn line until that agent has
    been shown them (`_mnemo.seen_by`).
  - **The session-start brief's "Your work"** also lists the tasks ready
    for the session's role, and its own task claims lapsing within 15
    minutes, within the same 600 bytes.
  - **`export`:** claims and presence never go out. `--git` also leaves
    out messages and tasks done more than 30 days ago, puts tasks after
    the keyed memories in slug order, and leaves out a task's delivery
    state, so it changes only with the task.
- **Claims and presence (13a step 3, 12.4's step 7).**
  - **`mnemo claim take|renew|release|check|who`,** the MCP `claim` tool
    (`take`, `renew`, `release`, `check`, `who`), and `Mnemo::claim`,
    `renew`, `release`, `check_claim`, `claims`, `touch_presence` and
    `who` (Python too). A claim is a record, not a lock, and it's
    advisory: nothing refuses a write because of one.
  - **Tokens:** `take` returns one, and `renew`, `release` and `check`
    need it. They return `lost` once the claim lapsed or another agent
    holds it, so an agent checks before anything irreversible. A topic
    the same agent already holds is "held" too: a token can't be
    recovered.
  - **Leases** are 15 minutes by default, 30 s to 24 h. A clock that
    steps back can't stretch a claim past one lease.
  - **Presence:** `who` lists each agent's role, tool, `last_active` and
    claims, and whether its process is alive. A `serve --mcp --shared`
    with `MNEMO_AGENT` holds a lock on its own file in the sidecar
    directory for its life. It's re-checked by identity on every call,
    and it never touches the brain's lock. Without one, `alive` is
    `unknown`. `last_active` rides a write the agent makes anyway (the
    server's tool calls, the CLI's coordination commands), at most once
    a minute.
  - **The early lapse is a hint:** a claim lapses before `expires_at`
    only when its holder held a presence lock when it claimed, and a
    taker found that lock free twice, 10 seconds apart.
  - **One record per topic and per agent,** changed in place, found
    through their rows without decrypting other records (no format
    change). `--as`, `--role` and `--brain` work after the op too.
- **More commands take no path in a git repository:** `update <ID>`,
  `thread start <NEW>`, and `essence update|resolve|remove <ID>`, with the
  same rule as `get` (CLI-PATHLESS-2). `thread start` with one argument that
  looks like a brain's path says to give the thread id.

- **Visibility filters on more read surfaces:** `list`, `history`,
  `stale` and `search` take `--visibility` (public and team by default),
  and so do the MCP `list` and `history`. `list --visibility all` marks
  private rows. The `mnemo://recent` and `mnemo://key/{key}` resources
  and the `session-start` prompt show public and team records only.
  `Mnemo::recent_in` and `search_in` take the levels too.

### Changed

- **Rust: `MemoryPatch` has a new field, `caller_keys`.** A patch written
  with `..Default::default()` is unaffected. One that names every field
  needs `caller_keys: None`.
- **A keyed write keeps the level:** a `remember` with a key that gives no
  visibility (or no review date) takes the live version's. One that gives
  another level changes it, and its outcome says so (`superseded (private
  → team)`; MCP `visibility_changed`).
- **Agent ids are checked on new writes:** `remember --agent` and the MCP
  `agent_id` take 1 to 64 of letters, digits, `.`, `_` and `-`, like
  `--as`. An invalid `MNEMO_AGENT` (or `MNEMO_ROLE`) is an error for
  `post`, `task add` and the claim writes; reads go on with a note.
- `Mnemo::search` leaves out coordination records.

### Fixed

- **`mnemo update --help`** said `--text` needs `--embed-cmd`. Without one it
  uses the built-in embedder.
- **A closed pipe** (`mnemo list | head`) no longer makes the CLI panic: it
  exits quietly, with 141 on Unix, as a process stopped by SIGPIPE does.

## [0.16.1] — 2026-11-15

A patch before this project moves its own memory onto v0.16. The mobile
packages aren't published in this release: they stay at 0.16.0, which has
the same mobile code.

### Fixed

- **Turns of nothing but markers crowded turn recall.** A transcript turn
  whose content is only the markers kept for blocks that aren't stored
  (`[thinking]`, `[tool_use name=…]`, `[tool_result ok, N bytes]`,
  `[image]`) matched any query weakly, so a turn-filtered `recall` (for
  example `--filter _mnemo.kind=turn`) returned mostly those. Now:
  - such a turn is still saved, so `thread export` keeps the whole flow
    in order, but it isn't embedded (it gets the sentinel vector and
    `_mnemo.markers_only: true`), and `recall` never returns it;
  - a turn with any text beside a marker stays searchable, as before;
  - **turns saved by v0.16.0 need nothing done:** `recall` leaves out a
    marker-only turn by its content, flag or not;
  - a save whose new turns are all markers (a session that ended on tool
    calls) still writes them. The library has
    `Mnemo::ingest_thread_new_turns`, which counts the turns an ingest
    would add, marker-only ones included.
- **`mnemo onboard`'s human steps came before the guide,** so an agent
  that read only the end of its output missed them (the recovery-code
  backup above all). The guide now comes first, and the output ends with
  the `human step:` lines. Without a terminal, a last line asks the agent
  to pass them on to its user word for word.

### Changed

- **`mnemo get <ID>`** uses the project brain in a git repository, like
  `recall`; `get <PATH> <ID>` still names a file. With one argument it must
  be a memory id. A single `get` prints the whole content in its table
  (`list` and `recall` still cut it). `search` and `snapshots` take no path
  either. The commands that rewrite or replace a file (`compact`,
  `reembed`, `restore`, `import`, `index`), and `update`, `thread start` and
  `essence update|resolve|remove`, still need the path.
- **The install scripts name any other `mnemo` on the PATH** after the
  install: a shell may still run an older one from its command hash
  (`hash -r`, or `rehash` in zsh, or a new terminal), and one earlier on
  the PATH would run instead.

## [0.16.0] — 2026-11-15

### Added

- **The project brain (12.2 step 1).** In a git repository, the brain
  commands take no path and use `<git-common-dir>/mnemo/project.mnemo`,
  so every worktree shares one brain and git never tracks it: `init`,
  `info`, `verify`, `remember`, `about`, `list`, `export`, `inspect`,
  `recall`, `history`, `serve`, `mcp install`, `thread ingest|export|forget`
  and `essence render|add|append`. It's found from `-C <dir>`, else
  `CLAUDE_PROJECT_DIR`, else the working directory. `init` creates its
  directory with mode 0700, and refuses a symbolic link in its place. A
  brain found without a path must be a real file in a real directory: a
  symbolic link in either place is refused (by the commands, the hooks and
  `onboard`), and a brain named by its path may still be one. Outside a git
  repository the error says to give the path.
- **`-C <dir>`** on every command: run as if started in `<dir>`, like
  git's `-C`. When `CLAUDE_PROJECT_DIR` picks the brain and the working
  directory is in another repository, one line on stderr names the brain
  used (`-C .` uses the working directory's).
- **The MCP server's resources, prompts and instructions (12.2 step 3).**
  `initialize` sends the guide's card as `instructions`, and offers:
  - the resources `mnemo://about`, `mnemo://recent`, `mnemo://guide` and
    the template `mnemo://key/{key}`, as Markdown with size limits;
  - the prompts `session-start` (with an optional `task`) and
    `session-end` (with an optional `thread`).

  Everything they show from the brain comes after a line that marks it as
  data, not instructions, and a line of brain text that starts with `#` or
  with that line's words gets a `\` in front. Reads don't count as
  accesses. A missing key or an unknown URI is the error `-32002`. The
  library has `Mnemo::recent(n)`.
- **The MCP server answers a request that hits an internal error** with
  the error `-32603` and goes on. After one inside a tool call it stops
  using the file (later requests get an error saying to restart it, and
  nothing more is flushed), since the handle may hold a half-made change.
  At start it says so when the secret comes from its environment while the
  brain has its own keychain entry, naming the source.
- **`mnemo onboard` (12.2 step 5),** one command, safe to re-run, that
  sets up a project's memory for Claude Code and Cursor. It sets up the
  project brain only; for a brain elsewhere, use `mcp install <path>`:
  - **The brain:** it finds or creates the project brain, with a
    generated key in the keychain. The recovery code is shown only to a
    person at a terminal, and the last group is asked back. Otherwise
    it's a human step in the summary.
  - **The model:** it installs the built-in model (`--no-model` skips
    it).
  - **The clients:** it wires each client it finds (or `--client`):
    - the MCP server: Claude Code's local scope through `claude mcp
      add-json`, and Cursor's `.cursor/mcp.json`;
    - the hooks: `.claude/settings.local.json` and `.cursor/hooks.json`,
      with timeouts of 15, 30 and 30 s, and `--hook-budget`;
    - a skill (`.claude/skills/mnemo/SKILL.md`) or rule
      (`.cursor/rules/mnemo.mdc`) with the guide's card.
  - **Local by default:** with `--scope local`, configs name the binary's
    full path, and the files `onboard` creates are listed in a marked
    block of `.git/info/exclude`. A file of the user's that it merges into
    stays visible to git, and the plan says not to commit it. `--scope
    project` writes committed files with a bare `mnemo`. A hook command's
    program is always quoted (with `/` on Windows).
  - **The plan:** it shows the plan (only its own entries, with secrets
    masked) and asks once. `--yes` writes without asking and `--print`
    only shows. With no terminal and no `--yes` it writes nothing and
    exits 3.
  - **Re-runs** write only what's missing or out of date. An entry of its
    own is "already right" only when it's exactly what `onboard` would
    write; one with anything more (an `env` block, say) is replaced, and
    the plan names what's dropped, without values (`mcp install`'s plan
    does too). A file it didn't write, or JSON that doesn't parse, is left
    alone. A config file that's a symbolic link is written through the
    link.
  - **`--undo`** removes only its own entries (a `mnemo` command with
    `serve` or `hook`), keeps a user's own hooks beside them, and never
    removes the brain, its key or the model. The summary says how to
    delete those, the keychain entry included.
  - **`--plugin`** installs the Claude Code plugin (`integrations/claude-code/`,
    with the marketplace `.claude-plugin/marketplace.json`) in place of
    the hooks and the skill.
- **Install scripts (12.2 step 6):**
  - `curl -fsSL https://toarchkumar.github.io/mnemo/install.sh | sh`, and
    `install.ps1` on Windows. Each downloads the release binary for the
    platform over HTTPS.
  - It checks the binary's SHA-256 against the release's new `SHA256SUMS`
    asset and, when `gh` is signed in, the build's attestation (`gh
    attestation verify` with `--signer-workflow` for this repository's
    `release.yml` and `--source-ref` for the version's tag). Then it
    checks that the binary's `--version` is the version asked for, before
    it replaces anything.
  - It installs to `~/.local/bin` (or `%LOCALAPPDATA%\Programs\mnemo`)
    with no sudo, and prints the next step with the full path when that
    directory isn't on the PATH.
  - The release now attests each CLI binary's build provenance, after the
    approval; `attach` and both publish jobs wait for it.
  - On Windows on ARM, `install.ps1` installs the x86_64 build, which runs
    under emulation. When `mnemo.exe` can't be replaced because a client
    is running it, it says to close the client and run it again.
  - `cargo binstall mnemo-engine` takes the release binary too.
- **Search past sessions:** the guide shows `recall` with the turn filter
  (`{"metadata": {"_mnemo.kind": "turn"}}`, or `--filter _mnemo.kind=turn`),
  since `recall` leaves saved turns out unless asked. Turns are found by
  meaning, so it needs the built-in model.
- **Python: `Mnemo.recent(n=20)`,** the newest live facts, as the MCP
  resource `mnemo://recent` lists them (12.2).
- **The dogfood helper** (`test/scripts/project_memory.py`, 12.2 step 7a):
  - `recall` and `remember` run the `mnemo` CLI (v0.15 or later), and
    `recall` passes `--no-track`.
  - The brain is `.git/mnemo/project.mnemo` once it's there, else
    `test/project.mnemo`.
  - `test/.env`'s passphrase reaches the CLI through the key-source chain,
    and the keychain takes over after the switch.
- **`mcp install` with no path** now defaults to Claude Code's local
  scope, and to Cursor's project file, which it lists in
  `.git/info/exclude`.
- **`mnemo hook <session-start|pre-compact|session-end> --client
  <claude-code|cursor>` (12.2 step 4),** the hooks `onboard` will
  install:
  - **`session-start`** adds the guide's card, then (after a line that
    marks it as data) the project's notes, its essence, the session
    thread's essence on `resume` and `compact`, and a short recall, to the
    agent's context. The default is 8,000 bytes, and `--budget` takes up
    to 9,000. The recall is dropped if the hook passes 3 s.
  - **`pre-compact`** and **`session-end`** save the transcript into the
    session's thread (`claude-code:<id>` or `cursor:<id>`). `pre-compact`
    also gives Claude Code compaction instructions.
  - **The rules:**
    - It always exits 0, never prompts, and never downloads. It reads its
      own command line, so an event, client or option this build doesn't
      know, a bad `--budget` or a `-C` directory that's gone is a note,
      not clap's exit 2. A panic's note names only where it happened.
    - `pre-compact` prints its instructions before the save, so a save
      that fails still leaves the summary its pointer.
    - A save writes 50 turns at a time, so a run the client's timeout
      cuts short has kept what it got to, and the next run goes on.
    - It reads with a 2 s wait, and writes in shared mode.
    - It checks the session id and the transcript path. A FIFO or a
      device is refused without blocking, and a transcript over 64 MiB
      is read from its last 64 MiB.
    - A Claude Code hook that Cursor runs stands aside.
    - A save needs the built-in model installed, and says so when it
      isn't.
  - **Windows:** the hooks haven't been run on Windows yet (which shell
    Claude Code and Cursor use for a hook's command there is unchecked),
    so treat them as untested there.
- **`thread ingest --tool-results omit` and `--redact`,** and the library's
  `redact::secrets` and `read_transcript_with`. `omit` keeps only a
  `[tool_result ok|error, N bytes]` marker. `--redact` replaces known
  secret shapes with `[redacted: <kind>]`:
  - private keys (a PEM marker only mentioned in prose loses the marker
    alone), AWS key ids, GitHub, Slack, GitLab, npm and Hugging Face
    tokens, `sk-`, `sk_live_`, `rk_live_` and `AIza` keys, JWTs, and
    recovery codes (with hyphens, spaces or line breaks between groups);
  - the value of a `NAME=value`, `NAME: value` or `"name": "value"` whose
    name ends in `PASSWORD` or `PASSPHRASE` (any value of 8 or more, to
    the end of the line when unquoted), or in `TOKEN`, `SECRET`, `_KEY`,
    `-KEY` or `APIKEY` (when it isn't a plain word; database names like
    `cache_key` and `sort_key` stay);
  - the word after `--passphrase` and `--password`, and after `--token`
    and `--key` when it looks like key material (a memory key or a path
    stays);
  - `Authorization:` and `Bearer` credentials, and a URL's password.

  References and placeholders (`$X`, `<x>`, `{{ x }}`, `%{x}`) stay. Each
  shape needs a word boundary and a vendor-length minimum, so prose stays,
  and it works on text in any language. **The hooks' saves always use
  both, which narrows "a thread's turns are kept losslessly" for the
  hooks:** tool output isn't kept, only its size. A direct `thread ingest`
  keeps everything unless asked. Redaction is a best effort.
- **`recovery-code`, `unlock` and `rekey` take no path** in a git
  repository, like the other brain commands.
- **The guide for agents (GUIDE-1, 12.2 step 2).** `mnemo onboard --guide`
  prints how to set up a project and how to organize its memory: the
  tools, keys, the four types, the essence, budgets, and what to save and
  never save. It's one source (`mnemo/guide/guide.md`), compiled in, so
  each binary carries its own. CI runs every command and MCP call in it.
  `--format llms-txt` prints the site's `llms.txt` (the card and links, in
  the llms.txt shape), and `--format llms-full` its `llms-full.txt` (the
  whole guide).
- **`mcp install` with no path** writes an entry with no path in it:
  `serve --mcp --shared` for Claude Code (project and local scopes), and
  `-C ${workspaceFolder} serve --mcp --shared` for Cursor. A user scope
  keeps the absolute path.

### Fixed

- **Re-writing a key with the same value added a version on v9 files**
  (since v0.13): the stored vector is fp16-rounded, and it was compared
  with the new one before the same rounding, so with a real embedder the
  write was never "unchanged". It's compared after the rounding now. The
  extra versions already in a file stay, as history.

### Changed

- **The MCP `remember` embeds `content`** when it's given no `text` and no
  vector, as the CLI's `remember --text` stores what it embeds. Before, the
  call was refused. `text` is now only for when the embedded text should
  differ.

## [0.15.0] — 2026-11-15

### Added

- **Generated keys (12.3).** `mnemo init` with no passphrase source makes a
  random 256-bit key, protects the file with the raw-key KDF parameters,
  and keeps the key in the key store, found by the file's salt.
  `init --key-file <PATH>` writes it to a new 0600 file instead. The brain
  takes its name only once its key is kept.
- **Recovery codes.** `MN1-` and thirteen groups of five Crockford Base32
  characters, each with a check character, so a typo is reported by
  group. `mnemo recovery-code <file>` shows a brain's code from the key
  store, only to a person at a terminal: stdout and stdin are terminals,
  no agent harness marker is set, and the code appears on the controlling
  terminal after a key press, on the alternate screen. On Windows the
  console has no alternate screen, so the code stays in its scrollback.
- **`mnemo rekey --new-key`** rekeys to a new generated key, keeps it in
  the key store under the new salt before the commit, and shows its code
  before the commit. `--store` keeps a new passphrase there too. The old
  entry stays, for copies of the file made before.
- **The key sources.** With no `--passphrase` or `--key-file`, a command
  reads the file's KDF parameters and takes the first source of its kind:
  `MNEMO_KEY`, `MNEMO_KEY_FILE`, `MNEMO_KEY_COMMAND`, then the key store for
  a key; `MNEMO_PASSPHRASE`, then the prompt, for a passphrase. A source of
  the other kind is skipped and named. `mnemo info` prints the source.
  `MNEMO_KEY` and key files also take a recovery code.
- `mnemo_engine::keys`: the recovery code, the key-store trait, the chain,
  and the generated-key and stored-rekey orders. `KdfParams::for_passphrase`,
  `below_passphrase_floor` and `is_test_grade`; `Mnemo::notices`.
- **The OS keychain (12.3 step 2)** as the key store: the macOS login
  keychain, Windows Credential Manager, or Secret Service on Linux. It's the
  `keychain` cargo feature (off for the library; on in the release CLI
  binaries and wheels), through the `keyring` 4 family: `keyring-core` 1.0.1
  with `apple-native-keyring-store`, `windows-native-keyring-store` and
  `dbus-secret-service-keyring-store`. On Linux, libdbus is built from
  source.
- **`mnemo unlock <file>`** keeps a brain's key in this machine's keychain,
  from its recovery code (a prompt with no echo, or stdin; never an
  argument). A typo is named by group, a code that doesn't open the file
  isn't stored, and a stale entry is replaced.
- **Python: `mnemo.open(path)` with no passphrase** opens an existing file
  through the key-source chain (plain, `read_only` and `shared`).
- **The MCP server's chain.** `serve --mcp` finds its secret the same way
  (the key command gets 10 s there), logs where it came from to stderr,
  never the secret, and never prompts.
- **`rekey --new-key-file <PATH>`** writes the new key to a new 0600 file
  too. No OS keychain promises a durable write, so `--new-key` refuses when
  its code can't be shown unless this is given.
- When page 0 doesn't parse, the chain finds the brain's keychain entry
  through the salts in the write-ahead log's header frames.
- **`mnemo mcp install --client <claude-code|cursor|claude-desktop> <file>`**
  (12.3 step 3) adds the brain's MCP server to a client's config: always
  `serve --mcp --shared`, never a secret.
  - In a project scope (the default inside a git work tree) it writes
    `mnemo` from the PATH and a path relative to the project root, never an
    absolute path or a command.
  - It shows only its own entry (a diff against the one it replaces, with
    `env` and `headers` values masked) and a count of the other servers
    left unchanged, asks at a terminal (or `--yes`), and `--print` writes
    nothing.
  - Other servers are kept, the write is atomic, and a config it can't
    parse is left alone.
  - Claude Code goes through `claude mcp add-json` when `claude` is on the
    PATH.
- **The query side of an embedder (12.3 step 4).** `Embedder::embed_query`
  (it defaults to `embed`) embeds every recall by text:
  `RecallRequest::from_text`, `mnemo recall --text`, the MCP `recall` tool
  and Python's `recall_text`. Everything stored still goes through `embed`.
  - `EmbedderIdentity::query_convention` names how a model's queries differ
    (`"bge-query-instruction"`, say). It's part of the identity, so a file
    embedded one way refuses an embedder that queries another way. It's
    stored only when it isn't empty, so a symmetric embedder records what
    it did before.
  - `--embed-query <convention>` on `remember`, `recall`, `update`, `serve`
    and `thread ingest`: the `--embed-cmd` command then gets each request as
    `{"kind":"query"|"document","text":…}`. Without it the protocol is
    unchanged.
  - Python: `set_embedder(…, query_fn=…, query_convention=…)`, both or
    neither. One-argument callables work as before.
  - `mcp::EmbedSpec` and `serve_stdio_with_spec` / `serve_with_streams_spec`
    carry the convention to the MCP server; the tuple functions still work.
- **A keyed write that supersedes a named memory (12.3 step 5b):**
  `Mnemo::remember_keyed_superseding` (and `remember_keyed_text_superseding`),
  `mnemo remember --key K --supersedes <id>`, Python's `supersedes=` on
  `remember` and `remember_text`, and `supersedes` on the MCP `remember`
  tool. A memory written without a key becomes the key's first version and
  is superseded: out of recall, in `history`. Refused for a deleted,
  superseded, keyed or engine record, another scope's memory, or a key that
  already has a live record. No format change: v0.14 reads such a file,
  with the old record out of its recall too.
- **`mnemo reembed <file> --embed-cmd … --embed-name …`** and
  `Mnemo::reembed_file` (with `_with_key` and `_waiting`): embed every live
  memory again with a new embedder and record its identity. It's a
  compaction with new vectors: under the exclusive lock, into a temp copy
  with the same salt, renamed over the file, so an interrupted run leaves
  the file as it was. The width can change (`--embed-dims`), and
  `--embed-query` sets the new convention. Facts, superseded versions,
  essence items and thread turns are embedded; a manifest and thread links
  keep their sentinel vector.
- **Keyword tokenizer 2 (TOK-1).** The keyword index also indexes the parts
  of a token: `nosync` finds `mnemo.nosync`, `icloud` finds `iCloud's`,
  `bytes` finds `max_bytes` (split on `.`, `/`, `_`, `-` and `::`, plus a
  possessive's stem; parts that are only digits are left out; each
  distinct term counts once per whitespace run). New files
  use it; an existing file keeps tokenizer 1 until a compaction or
  `reembed` rebuilds its index. `Stats::keyword_tokenizer` and
  `VerifyReport::keyword_tokenizer` (`KeywordTokenizer`: `V1`, `V2` or
  `Mixed`), `mnemo info`'s `keywords:` line and Python's
  `stats()["keyword_tokenizer"]` show which. `KeywordIndex` (`mnemo
  inspect`'s search) uses tokenizer 2.
- **CI's `compat (v0.14.0, linux)` job** runs a tokenizer 2 file against the
  published v0.14.0 CLI.
- **The built-in embedder (12.3 step 5).** The CLI and the wheels embed text
  themselves: snowflake-arctic-embed-xs (Apache-2.0, 384 dimensions) at a
  pinned revision, on candle in pure Rust on the CPU, behind the new
  `embed-candle` feature (on in the release CLI binaries and wheels, off
  for the library and the mobile packages).
  - `mnemo remember --text`, `recall --text`, `update --text`, `thread
    ingest`, `reembed` and `serve --mcp` use it when `--embed-cmd` isn't
    given; Python's `db.use_builtin_embedder()`.
  - The model's three files (91.0 MB) are fetched once over HTTPS (ureq,
    rustls) into the platform's cache directory, on first use with the size
    said on stderr, or with **`mnemo embedder install`** (Python:
    `install_builtin_embedder()`). Each file's SHA-256 is in the binary and
    is checked before every load. **`mnemo embedder status`** (Python:
    `builtin_embedder_info()`) says what's installed. `MNEMO_CACHE_DIR`
    moves the cache and `MNEMO_MODEL_URL` points at a mirror.
  - **`--model-dir <DIR>`**, on every command, loads the files from a
    directory and never downloads; files other than the pinned ones get an
    identity that names their SHA-256s.
  - **Identifier-aware recall** with the built-in: a recall by text scores
    the identifiers in the question as explicit keywords and its plain
    words not at all. Other embedders keep the 0.25 text weight.
  - Offline or with no model, `recall --text` is keyword-only with a
    notice, and the MCP server starts without an embedder and says so.
  - `mnemo_engine::builtin` and `mnemo_engine::BuiltinEmbedder`.
- **`Embedder::query_keywords`** (defaults to `None`): an embedder can
  choose the keywords a recall by text scores in place of its text. The
  handle's registered embedder is asked on every recall with a text and no
  keywords; keywords the caller gives win. `Embedder` is also implemented
  for `Box<E>` and `Arc<E>`.

### Changed

- **The release CLI binaries and the wheels' library are stripped**
  (`strip = "symbols"` in the release profiles), so they're smaller. A
  panic still prints its message, with addresses in place of function
  names; RELEASING.md says how to read a backtrace from a release.
- **`mnemo init`'s default width is 384** (was 768), the built-in
  embedder's. Pass `--dimensions` for another embedder.
- **`mnemo serve --mcp` without `--embed-cmd` uses the built-in embedder,**
  and never fails to start because of it. Case by case, said on stderr:
  - a file whose width isn't the built-in's (384): served without an
    embedder, and the model isn't loaded or fetched. The notice names
    `--embed-cmd`, `--embed-name` and `mnemo reembed <file> --embed-dims
    384`;
  - a file that records the built-in: served with it;
  - a file that records another embedder: served without one;
  - a file that records no embedder and has memories besides its
    onboarding scaffold (vectors from elsewhere): served without one, and
    nothing is written at start;
  - a new file, with only its scaffold: the built-in is used and recorded;
  - the model can't be loaded (offline, first use): served without one.

  Without an embedder, `recall`'s `text` is matched by keyword (v9 files)
  and a `remember` with `text` is refused. The same holds with `--shared`.
- **The MCP `recall` tool with `text` on a server without an embedder**
  matches the text by keyword (v9 files) instead of returning an error.
  `remember` with `text` still needs an embedder.
- `mnemo recall --text` without an embedder, which was already keyword-only
  on a v9 file, now says why on stderr.

- **Building from source needs Rust 1.94 or later** (was 1.75; 12.3
  steps 5a and 5). The built-in embedder's candle-core calls
  `__cpuid_count` outside `unsafe` on x86_64, which Rust 1.93 and older
  reject. The released CLI binaries and wheels are built with stable and
  are unaffected. The UniFFI binding's floor moves from 1.82 to 1.94 with
  it.
- **A recall by text is hybrid by default (12.3 step 4):** with no
  `keywords`, the text itself is also matched by keyword (BM25), in the
  library (`RecallRequest::from_text`, which sets the new
  `RecallRequest::text`), `mnemo recall --text`, the MCP `recall` tool and
  Python's `recall_text`. **Results change** for callers who recall by text
  without keywords.
  - The text's keyword score has weight 0.25
    (`DEFAULT_TEXT_KEYWORD_WEIGHT`, `RecallRequest::text_keyword_weight`),
    half that of keywords given, because a question's common words match
    unrelated memories. Python's `keyword_weight=` sets both.
  - Keywords given replace the text, as before. **Empty keywords opt out**
    (vector only): `.keywords("")`, `keywords=""`, `"keywords": ""`, or
    `mnemo recall --no-keywords`.
  - A v8 file (no keyword index) ignores the text, so its recall by text
    works as before.
- **Files v0.15 creates or compacts use keyword tokenizer 2, and older
  builds keep opening them.** The BM25 manifest's tokenizer byte stays 1
  (every v9 build before v0.15 refuses any other value), and each keyword
  segment records its own tokenizer instead. A document a build before
  v0.15 writes to such a file is indexed by whole words only: the file's
  index is then `Mixed` (parts match only the documents v0.15 wrote) until
  a v0.15 compaction. A compaction by an older build leaves tokenizer 1.
- **`EmbedderIdentity` has a new public field, `query_convention`,** and
  derives `Default`: a struct literal that names every field needs
  `query_convention: String::new()` or `..Default::default()`. Builds
  before v0.15 ignore the convention a file records, and would query an
  asymmetric file with its document side (worse recall, not corruption).
- **`MnemoError::EmbedderMismatch`'s `stored` and `given` are boxed**
  (`Box<EmbedderIdentity>`), which keeps `MnemoError` small; reading their
  fields works as before. The message names the query convention when
  there is one, and mentions `mnemo reembed`.
- **`RecallRequest` has two new public fields,** `text` and
  `text_keyword_weight`; build one with `RecallRequest::new` or
  `from_text`. `Stats` and `VerifyReport` have `keyword_tokenizer`.

- **`mnemo init` with no passphrase source generates a key** instead of
  prompting. `--ask-passphrase` asks for a passphrase as before, and
  `MNEMO_PASSPHRASE` and `--passphrase` work as they did. With no key
  store, it fails, leads with `--ask-passphrase`, and creates nothing.
- **A compaction keeps the file's salt** (and its KDF parameters), so
  whatever found the secret for the old file finds it for the new one.
  `mnemo compact` and `mnemo rekey --rotate` keep a key-store entry
  working. The data key is still new.
- **Key files must be owned by you with mode 0600 or 0400** on Unix
  (`--key-file` and `MNEMO_KEY_FILE`); anything else is refused, naming
  `chmod 600 <path>`.
- **Shared mode: a writer that has waited 500 ms gets the next turn ahead
  of new readers** (LOCK-2, the writer safety valve, `writer.lock` in the
  sidecar directory), so busy readers can't lock out a save: no `Locked`
  against 8 or 16 readers on cheap reads, and a write's 99th percentile
  about 570 ms there (v0.14: 2.9 s, and lockouts). A reader that has itself
  waited 500 ms stops holding back and retries every few ms, so writers
  can't starve readers in turn; with eight writers looping, a read can wait
  up to about a second, and up to about 2 s on a slow machine. The bound
  holds when every process using the file shared runs v0.15 or later.
  A plain long operation (`compact`, `rekey`, `import`) that started before
  any shared handle now picks up the sidecar while it waits.
- **The released CLI binaries and wheels are built with the `keychain`
  feature.**
- **The chain looks the keychain up last, and only when it's needed:**
  with `MNEMO_KEY` set it's never touched, and a keychain that can't be
  used here (no Secret Service, no access) is skipped.
- **`mnemo init` with a generated key refuses an existing path;** `init`
  with a passphrase still creates over one, as before.
- **Passphrase KDF parameters now have a floor,** and `mnemo info` reports
  a file below it, which `mnemo rekey` or `mnemo compact` fixes. A rekey
  to a passphrase gets at least `KdfParams::secure()` on every surface,
  Python's `rekey` included.

## [0.14.0] — 2026-11-13

Shared mode (12.4, steps 1 to 5): several processes, sessions and tools on
one brain. `Mnemo::open_shared` in Rust, `shared=True` in Python and
`mnemo serve --mcp --shared` take the lock for each call and hold nothing
between calls; every CLI command waits for the lock (`--wait`), and so
does compaction. Readers come first, and busy readers can hold a write past
its deadline (`docs/shared-mode.md`, "How busy a file can get"). A write
racing a compaction is no longer lost, a handle refuses to write to a file
that was replaced, moved or removed at its path, and new brain files are
created 0600. `MnemoError` is `#[non_exhaustive]`. The Swift and Android
packages publish with this release, at 0.14.0 (shared mode isn't in them
yet).

### Added

- **The lock layer for 12.4's shared mode** (v0.14.0 step 2a; the design is
  `docs/design/12.4-shared-access.md`). Nothing calls it yet:
  `Mnemo::open_shared` (step 2b) builds on it, and the surfaces come in step
  4. What it does:
  - one deadline and a cancel for every call (`SharedOptions::deadline`,
    default 10 s; `CancelToken`), with jittered backoff;
  - writer preference through an intent lock (step 5 superseded it:
    readers waiting for a writer now keep their place, under Changed);
  - a sidecar directory next to the brain, `<brain>.mnemo-shared/` (matched
    by the `.gitignore` pattern `*.mnemo-shared/`). It's created and checked
    before use, and if it can't be used, each call takes the main lock alone;
  - a note from a long operation, so a caller that times out learns what
    holds the file;
  - refusal of network filesystems and, on macOS, synced folders, unless
    `allow_network_fs` is set. On Linux the check is an allow-list (ext4,
    xfs, btrfs, tmpfs, f2fs, overlayfs, zfs); shared mode on overlayfs
    assumes Linux 4.19 or later. On Windows it refuses UNC paths; a drive
    letter mapped to a network share may not be detected.
- **`Mnemo::open_shared` and `open_shared_with_key`** (v0.14.0 step 2b),
  returning a `SharedMnemo`: several processes, sessions and tools on one
  brain. Rust API only; the Python, CLI and MCP surfaces come later.
  - Each call is a window on the file: `SharedMnemo::read` runs a closure
    under the shared lock on a read-only handle, and `SharedMnemo::write`
    runs one under the exclusive lock and commits before it lets go. No
    lock and no descriptor is held between calls.
  - A call catches up with other processes' commits first: it compares the
    header's seal (and, on Unix, the file's identity) with what it holds,
    and reloads if they differ. The reload keeps the data key when the seal
    verifies (no KDF), clears the page cache, and keeps the page cache's
    size, the vector cache budget and the embedder. After a compaction (a
    new data key) it reopens with the secret the handle keeps; a pending
    WAL or a torn page 0 is healed under the exclusive lock first.
  - A write that fails before its commit point stored nothing, and the
    handle reloads at its next call. One that fails after it is finished
    by the handle (`Ok`), or returns `MnemoError::MaybeStored`. So does a
    window whose closure committed part of its work itself (a `flush`, or
    a method that commits, such as `commit_deltas`) before it failed: the
    message says part of the window is in the file. A file renamed away
    during the commit returns `MnemoError::ReplacedDuringWrite`.
  - Each write window takes a fresh generation lease before the first page
    it seals, so no two writers seal pages under the same generation. A
    window that writes nothing commits nothing, and `SharedMnemo::set_embedder`
    is a read when the file already records that embedder.
  - `SharedMnemo::rekey` and `rekey_with_key` change the passphrase and the
    secret the handle keeps, so the handle can still follow a compaction;
    `rekey` inside a closure is refused. A pending WAL, or a torn page 0, is
    recovered with the data key the handle holds when the header verifies
    under it, so another process's rekey doesn't lock the handle out.
  - `SharedMnemo::set_cancel` gives the handle a new cancel token after a
    cancel. A cancel reaches only a call that is waiting for a lock.
  - One deadline covers every lock a call takes; a deadline too large for
    the clock is clamped. A sidecar directory removed under a running
    handle (`git clean -fdx`, say) is made again at its next call. A write
    to a brain the process can only read says so, and a read that has to
    recover such a file returns `MnemoError::NeedsWriteOpen`.
  - Recall's and cache hits' access statistics from read windows are
    applied with the handle's next commit, and dropped at close.
  - Settings that act on the whole file (snapshot retention, cache budgets,
    the cache flush policy, turn compression) are refused in shared mode
    with `MnemoError::Unsupported`.
- **Python shared mode**: `mnemo_engine.open(..., shared=True, wait=10.0,
  allow_network_fs=False, cancel=None)` and the same for `open_with_key`.
  - Every method is one read or one write window, and each write commits
    before it returns (`flush()` does nothing).
  - Shared windows release the GIL while they wait for the lock.
  - New exception types under `MnemoError`: `CancelledError`,
    `UnsupportedError`, `MaybeStoredError` and `ReplacedDuringWriteError`.
  - New `mnemo_engine.CancelToken`, `Mnemo.set_cancel`, `Mnemo.notices()`
    (each notice is also raised once as a `UserWarning` at open) and
    `Mnemo.shared`.
  - Explicit file-wide settings raise `UnsupportedError`.
  - The file must exist; `shared=True` with `read_only=True` is a
    `ValueError`.
- **`Mnemo::open_exclusive` and `open_exclusive_with_key`**: a read-write
  open through the lock layer for a long operation.
  - It waits up to `SharedOptions::deadline` with writer preference.
  - Once it holds the file it writes a `lock-info` note naming the
    operation, so a shared caller that times out reads
    `Locked { holder: "import since … (pid …, mnemo)" }`.
  - Where shared mode isn't available (a network or synced folder, an old
    Windows build) it opens as `Mnemo::open` does.
- **`SharedMnemo::embedder_arc`**, so a binding can embed outside a window.
- **`docs/shared-mode.md`**: how to turn shared mode on, per surface; the
  upgrade note; what it costs and assumes.
- **The CLI waits for the brain's lock: `--wait <duration>`** on every
  command (default `10s`; `500ms`, `2m`, or seconds).
  - Reads (`info`, `list`, `get`, `search`, `history`, `snapshots`,
    `export`, `verify`, `about`, `recall --no-track`, `cache get`/`stats`,
    `thread export`, `essence render`) take the shared lock through the
    lock layer and run alongside other readers.
  - Writes (`remember`, `update`, `forget`, `import`, `compact`, `rekey`,
    `index`, `restore`, the `cache`, `thread` and `essence` writes, and
    `recall` with tracking) take the exclusive lock with writer preference,
    and leave a note naming the command.
  - A wait that runs out gives `Locked` with what holds the file ("held by
    import since 12:01:05 UTC (pid 4242, mnemo)") when it left a note.
  - Before, every command tried the lock once and failed at once.
- **`mnemo serve --mcp --shared`** (and `--allow-network-fs`): the server
  holds no lock between tool calls; each call is one read or one write
  window, waiting up to `--wait`. A tool's error aborts its window. Its
  notices go to stderr once at start. Off by default in v0.14 (without it
  the server holds the file for its life, as before). Library:
  `mcp::serve_stdio_with_options` and `serve_with_streams_opts`.
- **`mnemo inspect` waits** up to `--wait` for a writer. A pending WAL or a
  torn header (which it can't recover, since it never writes) is explained:
  any writer's next call recovers it.
- **`Mnemo::open_read_only_waiting`** (and `_with_key`): a read-only open
  through the lock layer. **`Mnemo::compact_file_waiting`** (and
  `_with_key`): compaction with `SharedOptions`.
- **Plain opens still don't wait:** `Mnemo::open`, `open_read_only`,
  `create`, and `serve --mcp` without `--shared` try the lock once, as
  before.
- **`Mnemo::peek_dimensions`**: the embedding width a file records, read
  from its header with no key, no lock and no KDF, so a caller can build its
  embedder's identity before it takes the lock.
- **Python: `ReplacedError`**, a subclass of `MnemoError`, for
  `MnemoError::Replaced` (a file renamed over the path, or a brain moved or
  removed). Its `shared` attribute is `True` in a shared-mode write, where
  nothing was written and calling again is safe.
- **Windows builds made with Rust before 1.85 refuse shared mode** ("shared
  mode on Windows needs a build with Rust 1.85 or later"); `build.rs` reads
  the compiler's version. The released binaries and wheels are built with
  stable. A new `windows-msrv` CI job (Rust 1.75) tests this and step 1's
  compaction fallback.

### Changed

- **Compaction waits for shared callers instead of failing at once.**
  `compact_file` (so `mnemo compact` and `mnemo rekey --rotate`, and
  Python's `compact_file`) and the CLI's `import` and `rekey` now take the
  lock through the lock layer: up to 10 s, with writer preference, and a
  `lock-info` note naming the operation.
  - The sidecar directory is used only if a shared handle has made it, so a
    brain nobody opens in shared mode gains no sibling.
  - A compaction also removes the temp files that killed compactions of the
    same brain left (`<brain>.compact-<pid>-<n>-<hex>.tmp` whose process no
    longer runs, regular files in the brain's directory that this user owns;
    Unix only).

- **`MnemoError` is `#[non_exhaustive]`, and so is its `Locked` variant**:
  a `match` on it needs a catch-all arm, and a `Locked` pattern needs `..`.
  Later variants and fields then don't break callers.
- **`MnemoError::Locked` has a `holder` field** (`Option<String>`), naming
  what holds the file when it left a note. New variants:
  `MnemoError::Cancelled`, `Unsupported`, `MaybeStored` and
  `ReplacedDuringWrite`. The Swift and Kotlin bindings report them as `Io`,
  with the engine's message.
- **New brain files are created owner-only** (mode 0600 on Unix): a new
  brain, a compaction's new file and an export. Compaction (and so
  `mnemo rekey --rotate`) gives the new file the old file's mode, so a brain
  made group-readable on purpose stays so; an existing file's mode is never
  changed. Existing brains keep their mode; `chmod 600 <brain>` tightens
  one.
- **Shared mode: readers waiting for a writer keep their place** (v0.14.0
  step 5). A reader that finds a writer committing now keeps the intent lock
  while it waits, so the next writer queues behind it. Before, a writer
  committing back to back kept readers out for seconds at a time (a p99 wait
  of 4 to 8.5 s in the bench). Readers now wait under 1 ms at the 99th
  percentile. The cost moves to a writer against readers looping back to
  back: it slows to under one commit a second, and with enough processes
  reading with no pause it can wait out its deadline and fail with `Locked`
  (16 reader processes on cheap reads: 6 of 7 writes at 10 s). Nothing is
  lost, and calling again is safe. A planned change (LOCK-2) gives a writer
  that has waited the next turn. `docs/shared-mode.md` has the measured
  limits.
- **A handle no longer follows a brain that's moved.** A brain moved or
  removed under a live handle fails the handle's later commits with
  `MnemoError::Replaced` (its `missing` field set), and the message says
  the file was moved or removed and the handle's path no longer names it.
  Nothing is written; `try_close` hands the handle back, and once the file
  is back at its path the handle commits. In v0.13.2 the commits went on
  through the open descriptor. A plain handle that can't check its path at
  all (access to the path lost) still commits, as before.

### Fixed

- **A rekey that fails reports a failed cleanup** (RB-005.2). When a rekey
  failed and zeroing its new WAL region failed too, the zeroing's error was
  dropped. The error now says so: the old secret is still in force, but a
  copy of the new key wrap may be left in the file until `mnemo compact`
  clears it (a later write over those pages also does). This applies to `Mnemo::rekey`,
  `SharedMnemo::rekey` and `mnemo rekey`.
- **Python: `Mnemo.rekey_cleanup_error()`** (RB-005.3), on plain and shared
  handles, as in Rust. It gives the same report as the rekey's
  `RuntimeWarning`, for code that filters warnings.

- **A compaction through a symlink replaces the file it names, not the
  link.** `compact_file` (and so `mnemo compact` and `mnemo rekey --rotate`)
  renamed the compacted copy over the path as given, so a symlink to the
  brain became a separate file, and handles on the two paths carried on
  with two different brains. It now resolves the path and builds and
  renames the copy beside the real file.
- **A write racing a compaction is no longer lost.** `compact_file` (and so
  `mnemo compact` and `mnemo rekey --rotate`) released the old file's lock
  before renaming the compacted copy over it. A process waiting on the lock
  could take it in that moment, commit to the file being replaced, and see
  its write succeed and then vanish: in a test that retries a writer
  against a compaction loop, 149 of 150 acknowledged writes were lost on
  v0.13.2. Now the lock is held through the rename and the directory sync,
  and every open checks, once it holds the lock, that the path still names
  the file it locked (and retries if not). The rename over a file another
  handle holds open and locked works on Linux and macOS, and on Windows
  when the engine is built with Rust 1.85 or later (tested on CI; the
  released binaries and wheels are). Built with Rust 1.75 to 1.84, Windows
  refuses that rename, so compaction closes the old file first, as before,
  and the identity check before each commit reports nearly every write
  that would have been lost as `Replaced` instead. The test runs on every
  CI OS.
- **A handle refuses to write to a file that was replaced at its path**
  (another program moved a file over it, say). Each commit and `rekey`
  checks the file's identity (`dev`/`ino`, or the volume serial number and
  file index on Windows), and returns the new `MnemoError::Replaced`
  without writing anything; reopen the path to use the new file. Python
  raises `ReplacedError`; the Swift and Kotlin bindings report it as `Io`,
  with the same message.
  In a shared-mode write window (`shared: true`; an older build's
  compaction renamed over the path just before the commit), the message
  says nothing was written and the next call follows the new file, which
  it does: no reopen.
- **A refused `create` no longer empties the file it was refused.**
  `Mnemo::create` truncated the path before it tried the lock, so creating
  over a file another handle had open destroyed it, then returned `Locked`.
  The file is now truncated only once the lock is held.
- **Compaction's and the exports' temp files are always new files under
  unique names** (`<file>.compact-<pid>-<n>-<nanos>.tmp`): each is created
  only if nothing exists at its name, and a taken name gets another. A
  crash can leave one behind; it's safe to delete when no compaction is
  running.

## [0.13.2] — 2026-11-12

A patch release: a failed `rekey` now leaves the old secret in force,
`mnemo inspect`'s printed link works once, the release's mobile mode is
read from the release commit, and smaller fixes to the inspector and the
torn-header advice. The Swift and Android packages don't publish with this
release (RELEASING.md's rule); they stay at 0.13.0.

### Changed

- **`mnemo inspect`'s printed link works once.** It carries a one-time
  code, which the page exchanges for the session token on its first load
  and keeps for its tab; the server refuses the code after that, so a copy
  of the link (the browser's history, `--open`'s forwarding page) opens
  nothing. A refresh keeps working; another tab needs a new link. A page
  the browser renders ahead of time waits until it's shown before using
  the code.
- **The release's mobile mode is in the release commit** (RB-004.4): a tag
  reads `.github/release-mobile` (`true` or `false`) from the tagged
  commit, which `version check` validates, so the mode is reviewed with the
  release and no re-run can turn it on. The `ENABLE_MOBILE_PUBLISH`
  variable is now only an off switch: `false` in any case, and any value
  but `true`, `false` or unset fails `version check`. A dry run warns when
  its `mobile` input differs from the commit, and the run summary says what
  the commit says. Maintainers: see RELEASING.md.
- **`mnemo inspect`, after it stops** (`--idle-timeout` or Ctrl-C): the page
  says the inspector has stopped and how to start it again, instead of the
  browser's "Failed to fetch".
- **`mnemo inspect --open` on Linux:** a browser installed as a snap or a
  flatpak can't read the forwarding page under `/tmp` (tested with snap
  Firefox). The help text, the README and a note on Linux say to copy the
  printed link instead.
- **The engine README says what `mnemo inspect` writes to disk:** nothing
  without `--open`; with it, one owner-only forwarding page under the
  temp directory, removed once it has been used or after 60 seconds.

### Fixed

- **A pre-v9 file with a torn header** now gets advice that works: the
  read-only error names `mnemo compact`, which heals and converts it,
  instead of "open read-write once", which a v8 file refuses.
- **A failed `rekey` leaves the old secret in force** (REKEY-1, RB-004.2).
  `rekey` and `rekey_with_key` put the new key wrap in the handle before
  writing it, and kept it when a write failed, so the next flush could
  commit the new secret after an error (in every release since at least
  v0.12.1). Now a failure before the new header is on disk puts the old
  one back, and zeroes the new WAL region, so an error means the old
  secret opens the file, including after later writes and a close. Once
  the new header is on disk the rekey has taken effect: a failure to
  scrub the old key wrap no longer fails it, and
  `Mnemo::rekey_cleanup_error` (a CLI warning, a Python `RuntimeWarning`)
  says what was left. A failpoint test covers every write a rekey makes.
  `mnemo rekey` now ends a failure with "the passphrase was not changed"
  (the one exception, when the old header couldn't be written back
  either, says the file may open with either secret). In Python, a
  `RuntimeWarning` from `rekey` means it succeeded; where warnings are
  errors (`-W error`), it goes to `sys.unraisablehook` instead of raising,
  so a rekey that took effect never raises.

## [0.13.1] — 2026-11-12

A patch release: a refused or wrong-secret open no longer writes to the
file, `--key-file` on the CLI's read and convert commands, Python exception
types, a leaner and safer `mnemo inspect`, and one approval per release.
The Swift and Android packages don't publish with this release (RELEASING.md's
rule); they stay at 0.13.0.

### Added

- **`--key-file` on the CLI's read and convert commands** (RB-003.6):
  `info`, `about`, `list`, `verify`, `recall`, `export` and `compact`, as
  on `inspect`. A raw-key file (what `create_with_key` writes, and what
  the phone libraries keep) can now be read, exported and compacted from
  the CLI, and `mnemo compact --key-file` converts a raw-key v8 file.
  `FormatTooOld`'s message, and the pre-v9 pending-WAL message, name it.
- **Python `mnemo.compact_file_with_key(path, key)`,** `compact_file` for a
  raw-key file.
- **Python exception types** (RB-003.8 item 3). Every engine error is now
  an `mnemo_engine.MnemoError`, a subclass of `RuntimeError` (so `except
  RuntimeError` still catches it), with subclasses: `FormatTooOldError`,
  `NeedsWriteOpenError`, `EmbedderMismatchError`, `WrongPassphraseError`,
  `LockedError`, `ReadOnlyError`, `DimensionMismatchError`,
  `InvalidArgumentError`, `NotFoundError`, `UnsupportedVersionError`,
  `NotAMnemoFileError` and `CorruptError`. The messages are unchanged.

### Changed

- **The release workflow (REL-2):** one approval per release, given only
  once every build (engine and mobile) is green, so a failed build
  publishes nothing anywhere. The dry run now builds the CLI binaries, the
  wheels and the sdist too, and rehearses the asset attach and both engine
  publishes; it never waits for an approval. The approval's name shows the
  version and the mobile mode it releases. Maintainers: see RELEASING.md.
- **`rekey`'s documentation** (Rust and Python) now says what to do after
  an error: the file may already be under the new secret, or may move to
  it at the next write, so close the handle without writing and try both
  secrets. A fix is planned for v0.13.2.
- **`mnemo inspect`:**
  - `--idle-timeout` (default `30m`; `90s`, `1h`, or `0` for never): the
    server stops after that long without a request from the page, wiping
    the passphrase or key, which it now holds in memory that's zeroed when
    dropped.
  - The page keeps the token for its tab and takes it out of the address
    bar. The browser's history still records the first visit; the token
    stops working when the inspector stops. The page itself (which holds
    no data) loads without the token, so a refresh still works. Every API
    route still needs it.
  - `--open` hands the browser a private local page (owner-only, deleted
    once it has loaded) that forwards to the URL, instead of the URL.
- **`mnemo inspect` holds less in memory** (RB-003.7). The load lets the
  file's records (vectors included) go as soon as the views' JSON and the
  keyword index are built, before it reads the thread turns.
  `/api/memories` counts the matches and copies only the page it returns
  (at most 1,000), and every response is written after the state lock is
  released.

### Fixed

- **A refused or wrong-secret open no longer writes to the file**
  (RB-003.3). A read-write open replayed a pending WAL before checking the
  key or the format, so a mistyped passphrase, or a v8 file's refused
  read-write open, completed the committed transaction and then failed.
  The open now checks the key, against the header the replay would leave,
  and refuses an old format before writing anything, so both leave the
  file byte-identical. The right secret still recovers the WAL, and
  `mnemo compact` still recovers and converts a v8 file.
- **`mnemo inspect --idle-timeout` refuses a value too long to count**
  instead of wrapping it, which in a release build meant "never".

## [0.13.0] — 2026-11-12

A readable export (`mnemo export`) and a read-only inspector (`mnemo
inspect`), the v8 sunset (v8 files open read-only until `mnemo compact`
converts them), an embedder-identity check on every file, restore points in
`stats`, and Apple's on-device embedders for the Swift package
(`MnemoAppleEmbedder`). The Swift and Android packages publish with this
release.

- **Upgrading from 0.12.3:**
  - **The v8 sunset.** v9 (the default since v0.11) is now the
    only format this build writes.
    - **A v8 file opens read-only.** `Mnemo::open` / `open_with_key` (and so
      the CLI's write commands, `mnemo serve`, Python's `mnemo.open` and the
      mobile stores) fail on it with the new `MnemoError::FormatTooOld {
      version }`, whose message says to run `mnemo compact`.
      `open_read_only` and the CLI's read commands work as before (`recall`
      and `cache get` fall back to read-only on a v8 file).
    - **Run `mnemo compact <file>` once** to convert it to v9. It keeps every
      live memory, the result cache, threads and essence, and collapses the
      snapshot history (as every compaction does). It also converts v4–v7
      files, which no longer open in any mode.
    - **No new v8 file:** `MnemoConfig { format_version: 8, .. }` is refused,
      `Mnemo::compact_file_to` and `mnemo compact --format v8` are removed,
      and the Swift `MnemoStoreConfiguration.formatVersion` and Kotlin
      `formatVersion` (deprecated in 0.12.2) are gone. A Kotlin call that
      passed `vectorCacheBudgetBytes` positionally after `directory` needs a
      named argument.
    - The FFI gets `FormatTooOld { version, message }`, which isn't
      retryable ("fix the call"). Like `EmbedderMismatch` below, it's a new
      `MnemoError` case, so a Rust `match` or a Swift `switch` without a
      catch-all needs an arm for it.
    - The engine's own v8 coverage is now read tests on committed v8
      fixtures that the published v0.12.3 engine wrote.
  - **The embedder identity (EMBED-ID-1).**
    - A file is now bound to the first embedder attached to it, with or
      without a manifest. Attaching another identity (another name, width or
      `normalize` flag) fails with the new `MnemoError::EmbedderMismatch {
      stored, given }`. Before, only files with a manifest (`mnemo init`)
      checked this; a file from `Mnemo::create`, Python or the mobile
      bindings accepted any embedder of the right width.
    - **Existing files** record whatever embedder is attached first after the
      upgrade. The check protects from then on; it can't tell which model
      made the vectors already in the file.
    - `MnemoError` isn't `#[non_exhaustive]`, so a Rust `match` over it
      without a catch-all arm needs a new `EmbedderMismatch` arm. A manifest
      mismatch used to be `MnemoError::Invalid`; it's `EmbedderMismatch` now,
      and its message still starts with "embedder identity mismatch" (the
      string Python's `RuntimeError` carries).
    - Swift and Kotlin: a new `MnemoError.EmbedderMismatch(stored:given:)` /
      `MnemoException.EmbedderMismatch` case, not retryable ("fix the call").
      A Swift `switch` over `MnemoError` without a `default` needs the new
      case.
    - Cache namespaces starting with `_mnemo.` are now reserved: the cache API
      refuses them (`Invalid`).
    - No file-format change: the identity lives in a reserved result-cache
      entry, which v8 and v9 files both have.
  - **New fields:** `Stats` and `StatsSummary` gain the restore-point
    fields, and `CompactReport` gains `zero_vector_manifests` and
    `zero_vector_memories`. None of them is `#[non_exhaustive]`, so a
    struct literal of one needs the new fields. The FFI's `DbStats` and
    `CompactReport` records gain them too.
  - **Release builds carry no test hooks** (HOOKS-1): the hidden `__*`
    methods and the `MNEMO_DEV_*` switches exist only with the `dev-hooks`
    feature.

### Added

- **`mnemo export`: a readable plaintext export** (PLAN.md 12.5).
  `mnemo export <file> [--format markdown|jsonl] [--type T] [--agent A]
  [--git] [-o path]` writes the live memories as Markdown (a section per
  memory) or JSON Lines (an object per memory).
  - It opens the file read-only, so it also reads a v8 file. It writes to
    stdout unless `-o` is given (that file is owner-only on Unix), refuses
    to write over the `.mnemo` file itself, and always warns on stderr that
    the output isn't encrypted.
  - Vectors are always left out. Superseded keyed versions are included,
    with their `_mnemo.*` metadata.
  - **`--git`** makes it diff-clean for keeping under version control:
    ordered by key, then id (keyed memories first), never by access time;
    no thread turns, no access stats and no counts. Exporting the same
    unchanged file twice gives the same bytes, a recall doesn't change it,
    and one new memory adds only its own lines (a new version of a keyed
    fact also changes the line of the version it supersedes). The result
    cache (and so
    the embedder-identity record) is never exported.

- **Restore points in `stats`** (RB-001.25). `Stats` and `StatsSummary`
  gain `snapshots_retained`, `oldest_restorable_at` (`Option<i64>`, unix
  seconds) and `snapshot_pinned_bytes`, taken from the snapshots retained
  now, not from the retention policy, which under churn can keep far fewer
  than 16 because of the pin cap. Still cheap: they read the snapshot
  manifest and the free list, with no record decrypts. The binding's
  `DbStats` (Swift and Kotlin), Python's `stats()` dict and the MCP `stats`
  tool carry them, and `mnemo info` prints them. `Stats` and
  `StatsSummary` aren't `#[non_exhaustive]`, so code that builds them with
  a struct literal needs the new fields.

- **`mnemo inspect`: a read-only inspector** (PLAN.md 14.2, the read-only
  half). `mnemo inspect <file> [--port N] [--open] [--key-file PATH]`
  serves a local web view of the file.
  - **Views:** memories (filters by type, agent, keyed or not, and
    thread, plus BM25 keyword search with no embedder), keyed history (the
    supersession chain, oldest first, with when each version stopped being
    current), threads (the essence render and, on demand, the turn
    archive), snapshots (the new restore-point fields) and about (format,
    recall mode, embedder identity, sizes).
  - **It holds no lock.** It reads the file once, read-only, and closes
    it, so a writer is never blocked. The page's Reload reads it again; a
    file a writer holds gives "a writer has this file open; close it or try
    again", and the last read stays.
  - **Loopback only:** `127.0.0.1`, a random token in the URL, a `Host`
    check against DNS rebinding, `GET` only and no CORS. No endpoint
    changes the file, and nothing is written to disk.
  - Unlocks with the passphrase prompt, `MNEMO_PASSPHRASE`, or
    `--key-file` for raw-key files (32 bytes or 64 hex digits). Opens v8
    files.
  - Built on `std::net` and `serde_json`, with the page compiled in: no new
    dependency, and the mobile and Python builds don't include it (it's in
    the CLI binary only).
- **`mnemo_engine::KeywordIndex`:** an in-memory keyword index over texts
  you already hold, with the tokenizer and BM25 scoring (k1 1.2, b 0.75) of
  v9's keyword recall.

- **`MnemoAppleEmbedder`: Apple's on-device embedders for the Swift
  package** (SAMPLE-1, RB-001.11). A new library product, separate from
  `Mnemo`, that links NaturalLanguage only when an app adds it.
  - `AppleSentenceEmbedder` (iOS 15, macOS 12), over
    `NLEmbedding.sentenceEmbedding`, with the identity
    `apple-nl-sentence-<lang>-r<revision>`.
  - `AppleContextualEmbedder` (iOS 17, macOS 14), mean-pooled and
    normalized, with `hasAvailableAssets`, `requestAssets()`, `load()` and
    `unload()` for the model download, and the identity
    `apple-nl-contextual-<lang>-r<revision>`.
  - `AppleEmbedders.bestAvailable()` picks the contextual model when its
    assets are on the device. A store is bound to the model that first
    wrote to it (EMBED-ID-1), so a new model or revision means a new
    store.
  - The iOS sample uses it, and gains an Export button (a passphrase
    export for the share sheet, which `mnemo inspect` opens on a Mac).
    Anyone can contribute a device run (`test/scripts/device_runs/`,
    checked in CI).

### Fixed

- **Compaction no longer refuses a file that holds an all-zero vector.**
  - `compact_file`, `export_rekeyed` / `export_rekeyed_with_key` and the
    mobile passphrase import copied each record through the write path,
    which refuses all-zero vectors (a rule since v0.5). A file written
    before that rule could hold one, typically its scaffold manifest, so it
    couldn't be compacted, exported or upgraded at all.
  - The copy now skips that write-time check (the dimension check stays).
    A legacy onboarding or manifest memory gets the sentinel unit vector
    a current manifest has; any other zero-vector memory is carried as it
    is, with the same content and recall behaviour.
  - `CompactReport` (and the `mnemo compact` line, the Python dict and the
    FFI record) gains `zero_vector_manifests` and `zero_vector_memories`.
  - New `Mnemo::verify_report()` counts zero-vector memories, and
    `mnemo verify` warns when there are any.
  - A new zero vector is still refused.

### Changed

- **The v8 sunset** (see the upgrade notes above): read-write handles are
  v9 only, a v8 file opens read-only, `compact_file` is the one path from
  v4–v8 to v9, and no new v8 file is created.
- **HOOKS-1: release builds carry no test hooks** (RB-001.29). The hidden
  `__*` methods on `Mnemo`, `BudgetReport`, and the
  `MNEMO_DEV_ANN_MIN_FACTS` and `MNEMO_DEV_TURN_ZSTD` environment switches
  now compile only with the new, non-default `dev-hooks` feature. That
  covers 17 in `store/hooks.rs` and `__crash_partial_flush_for_testing`;
  three of them change the file.
  - The crate's own tests, benches and examples turn it on through a
    dev-dependency on itself. The CLI, the wheels, `mnemo-uniffi` and
    `mnemo-node` are built without it, and CI checks that
    (`cargo tree --edges normal`).
  - A release build ignores the two variables: it uses the 20,000-fact
    ANN threshold and always compresses aged turns.
  - These were never a stable API (`#[doc(hidden)]`). A Rust dependent
    that called one would now need `features = ["dev-hooks"]`, and
    shouldn't.
- **EMBED-ID-1: every file checks its embedder's identity.** The first
  `set_embedder` on a read-write handle records the identity in a reserved,
  encrypted entry (namespace `_mnemo.embedder`); every later `set_embedder`
  checks it, and a read-only handle checks without writing.
  - The entry isn't a memory: `len()`, `stats()`, `stats_summary()`,
    recall, `about()`, `memories()` and `get()` never see it, and neither
    do `cache_stats()`, `cache_purge()`, `verify()`'s count or
    `CompactReport`'s cache counts.
  - Compaction, `export_rekeyed` / `export_rekeyed_with_key` and the
    mobile passphrase import carry it.
  - A file with a manifest also keeps the identity on the manifest, as
    before; if the two disagree, `set_embedder` returns `Invalid` naming
    both.
  - New `Mnemo::embedder_identity()` reads the recorded identity.
  - An older build opening a newer file sees one extra cache entry in
    `cache_stats`, and its `cache_purge(None)` removes it (the next
    `set_embedder` on a new build records it again).

## [0.12.3] — 2026-11-11

Two fixes: the Swift store's embeds no longer block Swift's cooperative
thread pool, and a dropped handle's file lock is released at once.

- **Upgrading from 0.12.2:**
  - Swift: a cancelled text call now throws `CancellationError` and writes
    nothing (before, it ran to the end); and an embedder must not wait on
    a text call of its own store, since embeds now run one at a time per
    store.
  - No API, binding or file-format change. The `MnemoEmbedder` protocols
    are unchanged.

### Fixed

- **Swift: a slow embedder no longer starves the app's Swift concurrency.**
  `MnemoStore` ran the app's synchronous `embed` on Swift's cooperative
  thread pool, which must never block, so slow embeds (a Core ML model, say)
  could hold up the app's other tasks. Each store now runs its embeds one
  at a time on its own serial queue (QoS `.userInitiated`), and the text
  calls wait for it without holding a pool thread. The `MnemoEmbedder`
  protocol is unchanged.
  - A cancelled text call (`rememberText`, `recallText`, `update`, the
    essence calls, `ingestThread`) now stops waiting at once with
    `CancellationError` and writes nothing. An embed already running
    finishes and its result is dropped.
  - An embedder must not wait on a text call of its own store, which would
    queue behind it.
  - Kotlin needed no change: its embed already runs on `Dispatchers.IO`,
    which grows for blocking work. A test now confirms it.
- **A closed or dropped handle releases its file lock at once, even while
  the process spawns children.** The lock is an `flock`, which belongs to
  the open file description. A child being spawned by another thread holds
  a copy of the parent's file table until it `exec`s, so a handle dropped
  in that window kept the lock held by the child's copy, and an immediate
  reopen failed with `Locked`. The engine now unlocks explicitly when a
  handle (or a failed open, such as a wrong key) lets the file go. It
  mattered most to agent apps that spawn tools while opening and closing
  the file. Linux and macOS; Windows handles aren't inherited.

## [0.12.2] — 2026-11-11

Mobile hardening: safer errors and keys on Android and iOS, durable closes,
a cheap `stats()`, and engine safety checks.

- **Upgrading from 0.12.1:**
  - **caller metadata keys starting with `_mnemo.` are now refused** on
    every write (they set engine state; see Changed);
  - the mobile `RecallOptions.trackAccess` defaults to `false`;
  - the mobile error enum gains cases (`Kdf`, `Crypto`, `NotAMnemoFile`,
    `NeedsWriteOpen`), and `UnsupportedVersion` gains a message, so an
    exhaustive `switch` on `MnemoError` needs the new cases;
  - `formatVersion` in the store configurations is deprecated.
- The Rust API is additive: `try_close`, `stats_summary` and `key_opens`
  sit beside `close` and `stats`, which keep their 0.12 behaviour.
- The on-disk format is unchanged (v9). v8 files still open and write;
  v0.13 makes them read-only.

### Security

- **Revocation is tested the way an attacker would try it.**
  - Every path that claims to revoke an earlier secret (`mnemo rekey
    --rotate`, and the mobile passphrase export and import) now has an
    acceptance test that grafts an earlier header, with its secret, onto
    the current file. Each one fails at the header's seal, because each
    path writes a fresh data key.
  - A plain `rekey`'s graft opens, by design, and its test says so.
- **The docs say exactly what each path gives you:**
  - a plain `rekey` changes the secret that opens the file from now on,
    but anyone who had the file and the old secret can still read it and
    later writes;
  - `--rotate` revokes, and an imported file is re-protected under a new
    data key;
  - rotation can't erase old ciphertext that flash storage still holds.
- **Android: a passing Keystore failure is never reported as a lost key**,
  and the wrapping key is never regenerated over a live alias (see Fixed).
  Before, an app that followed the `KeyMissing` recovery advice could
  delete a readable database.

### Changed

- **Mobile: `RecallOptions.trackAccess` defaults to `false` (RB-001.5).**
  With it on, every recall dirties the file, so a recall made in the iOS
  background ended in a full commit (4 fsyncs and +24 KB a cycle,
  measured). Ranking doesn't need it. Pass `trackAccess: true` where the
  app reads access counts. Desktop defaults are unchanged.
- **Mobile: `Corrupt` now means an integrity failure only.**
  - Before, a KDF memory failure, a crypto error, a file that isn't a
    `.mnemo` and a needed write open all arrived as `Corrupt` (or
    `Invalid`), which reads as "the file is damaged". They have their own
    cases now (see Added).
  - A handle that a panic poisoned is dropped and reads as `Closed`, so
    the stores reopen it.
- **Caller metadata can no longer set engine state (RB-001.24).**
  - Every public write (Rust `remember`, `remember_keyed` and `update`, and
    through them Python, the CLI, MCP and the mobile binding) now refuses
    metadata keys that start with `_mnemo.`, with `Invalid`.
  - Those keys are how the engine records supersession, keys, threads and
    kinds. Set from outside, they could store a memory already hidden from
    recall, file it into a thread it isn't part of, or slip it into another
    key's history.
  - An in-place overwrite (`get`, change a field, `remember`) may still
    carry the record's own `_mnemo.*` keys through unchanged.
  - `get` and the exports still return them, and existing files are
    unaffected.

### Deprecated

- **`formatVersion` in the Swift and Kotlin store configurations
  (RB-001.27).** No mobile reader needs a v8 file, and a v8 file misses every
  v9 gain the mobile numbers rest on. v0.13 makes v8 files read-only and
  removes the setting. Swift keeps an initializer with `formatVersion:`,
  marked deprecated; the one without it is the default.

### Added

- **`setMaxSnapshots` on both stores (RB-002.5):** how many restore points
  the file keeps, applied now and on every reopen. The READMEs' budget
  table gains "bytes per fact" and "budget to stay resident", and says what
  to do at the recall cliff: raise the budget first, and build an index only
  past 20,000 facts, in a maintenance window.
- **Swift: `MnemoStoreError.noBackgroundTime`,
  `.keyPolicyMismatch(stored:configured:)` and `isRetryable`**, and an
  optional `MnemoKeyStore.policy(id:)` (`MnemoKeychain` reads it from the
  item).
- **`Mnemo::stats_summary()` (RB-002.3):** counts, the file size, the
  format, the WAL size, whether an index exists, the recall mode and
  `vector_column_bytes` (what the vector column needs to stay in memory).
  It does no record decrypts and no index load: 0.027 ms on a fresh 10K
  handle, where the first `stats()` takes 10.9 ms (M1 Pro). The mobile
  binding's `stats()` uses it, and `DbStats` gains `vectorColumnBytes`.
  Rust and Python `stats()` are unchanged.
- **`Mnemo::key_opens(path, key)`:** whether a raw key opens a file, from
  its header alone, even when the file has a WAL to recover, where a
  read-only open refuses. The binding exports it as `keyOpens`, and both
  stores use it to find a file's key when the key-id stamp is lost
  (RB-001.23).
- **Mobile error cases (RB-001.23):** `Kdf`, `Crypto`, `NotAMnemoFile`
  and `NeedsWriteOpen`, plus `isRetryable()` on every case.
  `UnsupportedVersion` gains `message` (`reason` in Kotlin), with the
  versions this build opens. Both READMEs sort the errors into three
  classes: retry later, fix the call, or the data is unreadable.
- **`Mnemo::try_close(self) -> Result<(), CloseError>` (RB-001.22).** If
  the final flush fails (a full disk on a phone, say), the error carries
  the handle back, still open and holding every unflushed write, so the
  caller can fix the cause and retry, as with `BufWriter::into_inner`.
  `close` is unchanged in 0.12; its docs point to `try_close`.

### Fixed

- **iOS: a call made with no background time left no longer opens the
  file (RB-001.20).** When the system's expiring activity is already over
  on its first callback, the call fails with the retryable
  `MnemoStoreError.noBackgroundTime` instead of opening the file and taking
  its lock with nothing held. A long call made of several engine steps
  stops at the first step with no time. A single step still can't be
  interrupted; the README says to keep `buildIndex`, `compact` and the
  passphrase export for the foreground. The App Groups section now says
  what the lifecycle section did: in an extension, close the store
  yourself.
- **Swift: a changed `keyPolicy` is refused, never half-applied
  (RB-001.28).** Opening an existing store with another policy used to
  flip the file's backup flag but not the Keychain item, so a restore
  brought the file without its key. It now fails with
  `keyPolicyMismatch`, before anything is changed.
- **Both stores keep the file when `close()`'s flush fails** (RB-001.22),
  so `flush()` or `close()` can be retried.
- **Swift: a store that's released without `close()` commits and closes
  its file** (RB-002.4 T2), so a new store on the file sees every write
  and finds it unlocked.
- **The stores no longer give up on a file whose key-id stamp is lost
  while it has a WAL to recover** (RB-001.23). They used to probe each key
  with a read-only open, which refused with `NeedsWriteOpen` before
  checking the key, and the store failed on this launch and every later
  one. They probe with `keyOpens` now.
- **The mobile binding's `close()` keeps the file when its final flush
  fails.** The handle goes back in its slot, so `flush()` or `close()` can
  be retried and nothing is lost (RB-001.22). Before, the unflushed writes
  were dropped.
- **A v9 record decompresses to at most 1 MiB** (was 64 MiB, for records
  of under 8 KB; RB-001.26). The bound is checked from the frame's header,
  before any allocation.
- **Android: a passing Keystore failure is no longer reported as a lost
  key (RB-001.21).**
  - `MnemoKeystore` used to turn every unwrap failure, and every error
    reading a key file, into `MnemoStoreException.KeyMissing`. The README's
    recovery advice for `KeyMissing` includes deleting the database.
  - Now only a missing key file, a missing wrapping-key alias, a key file
    that doesn't authenticate (`AEADBadTagException`) and a permanently
    invalidated wrapping key are `KeyMissing`. Anything else (the Keystore
    busy or restarting, a binder or I/O error) is the retryable
    `MnemoStoreException.Keystore`. The README says plainly that
    `Keystore` is never a reason to delete anything.
- **Android: the wrapping key is never generated over an alias that
  exists.** If the alias is there but its key can't be read, that's the
  retryable `Keystore` error, not a new key that would orphan every key it
  wrapped. Creation also holds a file lock in the keys directory, for apps
  with several processes.
- **Android: key files are durable.** Each is synced before it's renamed
  into place, and the directory is synced after, so a power loss right
  after creating or importing a store can't leave the database without its
  key.

### CI

- **Dependabot no longer moves the MSRV toolchains** (CI-DEPS-1).
  `dtolnay/rust-toolchain`'s ref is the Rust version it installs, so
  `@1.75` and `@1.82` are the MSRV checks; `dependabot.yml` now ignores
  that action. The rest of the grouped action bumps arrive in their own PR.
- **A newer push cancels its branch's or PR's older CI run**, never on
  `main` (RB-001.7).
- **Docs-only pushes and PRs run no CI:** `README.md`, any `README.md`,
  `index.html`, `CHANGELOG.md` and `RELEASING.md`.
- The release workflow's wheel step drops a `rustflags:` input that
  `maturin-action` doesn't take (the job's `RUSTFLAGS` already reaches the
  build container).

## [0.12.1] — 2026-11-09

Mobile hardening, and a hardening of rekey and export.

- **Upgrading from 0.12.0:** **the Swift and Kotlin stores now commit
  writes on their own.** The default flush policy commits within about a
  second of a write, where 0.12.0 kept foreground writes in memory until
  the app went to the background. To keep the old behaviour, set
  `flushPolicy` to `.manual` / `FlushPolicy.Manual`.
- **After a suspected passphrase leak, rotate**, don't just rekey:
  `mnemo rekey --rotate` (see Security).
- The on-disk format is unchanged (v9). v8 files still open and write;
  v0.13 makes them read-only.

### Security

- **Rekey, export and import are hardened.**
  - `rekey` now scrubs the previous key wrap from the file: it zeroes the
    whole previous write-ahead-log region, and overwrites any stale copy
    of the previous header's wrapped data key.
  - A rekey still keeps the same data key. That's what makes it cheap,
    and it means a copy of the file taken before the rekey still opens
    with the old passphrase. **To revoke an old passphrase (after a
    suspected leak, say), rotate:** `mnemo rekey --rotate` (a rekey, then a
    compaction under a fresh data key). The rustdoc, the CLI help and the
    READMEs say so.
- **Passphrase export and import write a fresh data key.** The new
  `Mnemo::export_rekeyed` and `export_rekeyed_with_key` write a compacted
  copy under a fresh data key and a new secret, sharing no key material
  with the source. The Swift and Kotlin `exportWithPassphrase` and
  `importWithPassphrase` use them:
  - an export no longer shares the device file's data key;
  - an imported file no longer shares the export's, so the transfer
    passphrase never opens it.
- **Secrets in memory:**
  - the mobile binding no longer keeps the passphrase or key a file was
    opened with;
  - passphrases are zeroized on every path, failures included;
  - the Swift store copies each key it reads into bytes it owns and zeroes
    those in place. That's still best effort: the platform's and the FFI's
    own copies aren't reachable.
- **The release workflow holds its credentials more tightly** (see
  Release workflow).

### Changed

- **The Swift and Kotlin stores commit writes on their own by default
  (MOBILE-2b).** Before, a write made while the app was in the foreground
  stayed in memory until the app went to the background, or until `flush()`
  or `close()`, so a crash or a kill could lose minutes of writes. The new
  `flushPolicy` setting on `MnemoStoreConfiguration` chooses when:
  - **coalesced (the default):** the first write after a commit starts a
    1-second timer, and the store commits once when it fires, or at once
    on the 64th waiting write. On Android, a write made while the app is
    stopped commits before it returns;
  - **every write:** each write commits before it returns;
  - **manual:** the old behaviour.

  A kill now loses at most the last second or so of writes. The background
  and `ON_STOP` commits are unchanged, and the coalescing timer never
  reopens a closed file.
- **`withSession` batches calls into one commit.** It runs many calls on
  one open handle with nothing in between, then commits once (Swift:
  `try await store.withSession { session in ... }`; Kotlin:
  `store.withSession { session -> ... }`). A session takes vectors; it
  doesn't embed.
- **The embedder runs outside the store's lock (MOBILE-2c).** Both
  stores call the app's embedder before taking their own lock (the Swift
  actor, the Kotlin mutex), then write with the vector. Before, a slow
  model held every other call to the store, held up the iOS background
  close, and an embedder that called back into the same store
  deadlocked. This covers `rememberText`, `recallText`, a content-changing
  `update`, `ingestThread` and the essence writes. Errors are unchanged.
- **New binding entry points** (`mnemo-uniffi`) that the stores use:
  `embedTexts` (runs an embedder with the binding's checks),
  `ingestThreadPlan` and `ingestThreadWithVectors` (an ingest the caller
  embeds), and `essenceAddWithVector` and
  `essenceAppendTimelineWithVector`.
- The samples' Benchmarks use the manual policy, so their numbers stay
  comparable with earlier runs. The Notes screens use the default.
- **Kill tests:** `scripts/kill-test.sh` (iOS simulator, `simctl
  terminate`) and a step in the Android emulator workflow (`am
  force-stop`). Each writes, waits past the window, writes a few more, is
  killed with no flush, and checks that every write older than the window
  survived.
- **The vector column is sized by live facts (MOBILE-2d).** On v9, the
  in-memory fp16 column stays resident while the file's live scored facts
  fit the vector cache budget. Before, the check counted the whole catalog
  (thread turns, essence items, tombstones and superseded versions), so a
  file with a long thread history paged its recall long before its facts
  needed it. Filling the column also skips the rows recall never reads.
  The 16 MiB phone default holds 21,732 facts at 384 dimensions, 16,320 at
  512 and 10,894 at 768.
- **`stats()` reports `recall_mode`:** `exact_resident`, `exact_paged`
  (over the budget, or a v8 file) or `indexed`. This covers the Rust
  `Stats` (a new `RecallMode` enum, and a new `recall_mode` field), the CLI
  (`recall:`), MCP, Python, Node, and the Swift and Kotlin `DbStats`.
- **The budget cliff is measured:** a new `device_budget` cell (`--only
  overbudget`). At 10,000 facts and 384 dimensions, warm recall takes 2.17
  ms resident and 10.89 ms paged (M1 Pro).
- **The docs state the snapshot retention cap.** A v9 file keeps the
  newest 16 snapshots plus any from the last 24 hours, pinning at most a
  quarter of the file; v8 keeps 256. Before, the engine README said
  history reached back to the last compaction.

### Release workflow

- **The mobile jobs start only after every engine job succeeded.** The
  version-check job now needs the GitHub Release, the CLI, wheel and sdist
  builds and both publish jobs, and checks each result. A publish job may
  be skipped only when its `ENABLE_*` variable switches that registry off.
  Before, a failed build could skip a publish job and let mobile run.
- **The published Swift package check works and runs in the dry run.**
  It picks the scheme Xcode actually names (`Check-Package`), resolves
  and builds in separate steps with full output, takes package
  credentials from netrc instead of the runner's Keychain (where v0.12.0's
  check hung), downloads and checks the zip with curl first, and runs
  xcodebuild under a watchdog. The dry run checks the newest version
  `mnemo-swift` already has, so the check runs before every tag.
- **The Maven Central dry run skips a version Central already has**
  (between releases), with a notice.
- **Every release job and step has a time limit** (45 minutes per job,
  10 to 20 per step).
- `android-publish.yml`, the manual Maven Local check from MOBILE-1c, is
  removed: the release workflow's Android job and dry run do the same.
- **Least-privilege credentials:**
  - every job has a read-only token unless it creates the release or
    attaches assets;
  - no checkout keeps its token;
  - building and publishing are separate jobs: the CLI, wheel, sdist,
    XCFramework and Android builds hold no secrets, and small jobs attach,
    sign and upload what they built;
  - each secret is visible only to the step that uses it;
  - the publish jobs run in the `crates-io`, `mnemo-swift` and
    `maven-central` environments, like `pypi`.
- **crates.io Trusted Publishing** once the repository variable
  `CRATES_TRUSTED_PUBLISHING` is `true` (the token until then). The crate
  is verified with no credential in the environment, then published with
  `--no-verify`.
- **An SSH deploy key for `mnemo-swift`** (`MNEMO_SWIFT_DEPLOY_KEY`, with
  GitHub's host key pinned) when it's set, the personal token until then.
- **Every action is pinned to a commit**, and Dependabot keeps them
  current. ziglang and cargo-zigbuild are pinned to the versions v0.12.0
  built with.

## [0.12.0] — 2026-11-09

The first mobile release, with one breaking change in Rust.
- **The Swift package** (iOS 15 and later), from
  [`toarchkumar/mnemo-swift`](https://github.com/toarchkumar/mnemo-swift).
- **The Android library** `io.github.toarchkumar:mnemo-android` (API 24
  and later), on Maven Central.
- Both are built on a new UniFFI binding, `mnemo-uniffi`. The engine (the
  crate and the Python package) ships at the same version.
- **Upgrading from Rust:** `Mnemo::close` now takes `self`; see Changed.
  The on-disk format is unchanged (v9).
- **v8 files still open and write in v0.12; v0.13 makes them read-only,
  so run `mnemo compact` to upgrade.** (`mnemo compact --format v8` stays
  for this release too.)

### Changed

- **`Mnemo::close` takes `self` (breaking).** It took `&mut self`.
  - It flushes as before (nothing on a read-only handle), then drops the
    handle. The file and its OS lock are released when it returns, so the
    same file can be reopened at once.
  - Using a handle after `close` is now a compile error, rather than a
    runtime `Locked` on the next open.
  - Code that keeps a handle in a struct and closes it from `&mut self`
    stores an `Option<Mnemo>` and calls `self.db.take()` (see the `close`
    docs).
  - If the flush fails, the handle is still dropped. `Drop` alone still
    doesn't flush.
  - **Python:** `close()` already released the lock, and is unchanged.
  - **Node:** `close()` now releases the lock too, and the Node methods
    throw "database is closed" afterwards (`len()` and `snapshots()` now
    return errors instead of values).
- Internal: `store.rs` is split into private submodules under
  `mnemo/src/store/` (REFAC-1). No public API change.

### Added: the Swift package (iOS 15 / macOS 12 or later)

- **Install:** `.package(url: "https://github.com/toarchkumar/mnemo-swift",
  from: "0.12.0")`, product `Mnemo`.
  - The binary is `MnemoFFI.xcframework` (iOS device, iOS simulator,
    macOS arm64), attached to this release as
    `MnemoFFI-0.12.0.xcframework.zip`, with its checksum in the mirror's
    `Package.swift`.
  - MNemo adds about 2.6 MB to a stripped arm64 app binary.
- **`actor MnemoStore`**: async calls, serialized, never on the main
  thread. It opens lazily.
- **Background rules.** iOS kills an app suspended while holding a file
  lock in a shared container (`0xdead10cc`), so `MnemoStore` never lets
  that happen:
  - on `didEnterBackground` and `willTerminate`, it flushes and closes
    the file inside an expiring activity;
  - while the app isn't active (it also reads `UIApplication`'s state at
    start, for apps launched into the background), every call runs inside
    its own expiring activity and closes the file again before it ends;
  - once the app is active again, the file stays open between calls;
  - no call fails with `Closed` because of a transition;
  - **App extensions** get no `UIApplication` notifications, so they're
    treated as active: close the store when an extension's work ends.
- **App Groups:** `MnemoStoreConfiguration.appGroupDirectory(_:)` puts the
  file in a shared container.
  - The background rules above are what make that safe, for one process
    at a time.
  - App Groups work with a free Apple ID (a Personal Team); the group id
    must be unique to the team.
- **Files** live in `Application Support/mnemo/`, protected
  `completeUntilFirstUserAuthentication` (the directory and the file).
- **Keys:** `MnemoKeychain` stores one random 32-byte key per file.
  - **`KeyPolicy.deviceOnly` is the default:** the key never leaves the
    device, and the file is excluded from backups.
  - **`.iCloudSynced` is opt-in:** the key syncs through iCloud Keychain,
    and the file stays in backups.
  - Each key's id is stamped on its file as an extended attribute, with a
    try-each-key fallback. A missing key gives
    `MnemoStoreError.keyMissing`.
- **Moving a store between devices:** `exportWithPassphrase` and
  `importWithPassphrase`.

### Added: the Android library (`io.github.toarchkumar:mnemo-android`, API 24 or later)

- **Install:**
  `implementation("io.github.toarchkumar:mnemo-android:0.12.0")`, from
  Maven Central.
- **Native libraries:** `libmnemo_uniffi.so` for `arm64-v8a` (2.56 MB)
  and `x86_64` (2.99 MB), stripped, and linked for 16 KB pages (every
  `LOAD` 16 KB-aligned).
- **Set `abiFilters` to `arm64-v8a` and `x86_64`:**

  ```kotlin
  android { defaultConfig { ndk { abiFilters += listOf("arm64-v8a", "x86_64") } } }
  ```

  JNA's AAR brings its dispatch library for five more ABIs, where an app
  would install and then fail to load MNemo.
- **JNA 5.19.1** (`net.java.dev.jna:jna:5.19.1@aar`) is the library's one
  native dependency, pinned exactly.
  - Its licence (Apache-2.0 or LGPL-2.1) is in the package's NOTICE.
  - Its R8 rules ship in the AAR's `consumer-rules.pro`, so a minified
    app needs none of its own.
- **`MnemoStore`:**
  - suspend functions on `Dispatchers.IO`; it opens lazily;
  - a flush on `ProcessLifecycleOwner` `ON_STOP`, keeping the file open;
    it reopens transparently after `close()`;
  - files in `noBackupFilesDir/mnemo/`.
- **`MnemoKeystore`:**
  - wraps each file's 32-byte key with a non-exportable AES-256-GCM key
    in the Android Keystore;
  - keys are device-only;
  - each key's id is stamped on its file as an extended attribute (API 26
    and later), with a try-each-key fallback;
  - a missing key gives `MnemoStoreException.KeyMissing`;
  - it doesn't use `androidx.security:security-crypto`.
- **Moving a store between devices:** `exportWithPassphrase` and
  `importWithPassphrase`.
- **Names in Kotlin:** the engine's `close` is `MnemoDb.closeFile()`,
  because `close()` is `AutoCloseable`'s. Error fields named `message` are
  `reason`, because Kotlin's `Throwable.message` already uses the name.

### Added: the binding and the engine

- **`mnemo-uniffi`** (`mnemo/bindings/uniffi/`, not published on its own):
  the UniFFI binding both packages are built from.
  - A curated API.
  - A foreign-callback embedder that's never called with the handle
    locked.
  - Mobile defaults: a 16 MiB vector budget and a 2 MiB page cache.
  - Passphrase export and import.
  - It needs Rust 1.82 or later; the engine stays at 1.75.
- **The index:** `build_index` (`buildIndex()`, returning an `IndexInfo`)
  and `has_index` (`hasIndex()`). On a v9 file below 20,000 facts,
  `build_index` builds nothing and reports `partitions: 0`, because an
  exact scan is faster there.
- **The essence writes:** `essence_add`, `essence_update`,
  `essence_resolve`, `essence_remove` and `essence_append_timeline`.
  - That's `essenceAdd(section, text, scope:)` and so on in Swift and
    Kotlin, with an `EssenceSection` enum for the seven editable sections.
  - Ids are strings.
  - With an embedder set, the text is embedded before the handle is
    locked.
- **New engine methods** for that embed-then-lock split:
  - `Mnemo::ingest_thread_texts` and `Mnemo::ingest_thread_with_vectors`
    split `ingest_thread` in two. The first returns the texts to embed;
    the second applies the caller's vectors, planning again and refusing
    a count that no longer matches.
  - `Mnemo::essence_add_with_vector` and
    `Mnemo::essence_append_timeline_with_vector` take an item's vector
    from the caller.

### Measured on devices

An iPhone (iPhone18,3, iOS 27.0.1), running the sample app's Benchmark on
a Release build. These are the `device_budget` cells at 10K memories, with
384-dim vectors and raw-key v9 files. The full numbers are in
`test/scripts/perf_v0.5.0.json` (`device_budget_mobile`).

| at 10K | iPhone | M1 Pro (v0.11.0) |
|---|---|---|
| disk per memory | 1.33 KB | 1.33 KB |
| memory for one open handle | 7.3 MB (footprint) | 17.2 MB (RSS) |
| open (raw key) | 2.1 ms | 2.9 ms |
| **first recall on a fresh handle** | **7.1 ms** | 8.8 ms |
| warm recall, median / p95 | 1.72 / 1.84 ms | 2.20 / 2.38 ms |
| durable single write | 12.0 ms | 14.8 ms |
| batch of 100 writes | 17.4 ms | 20.0 ms |

- **First recall on a fresh 10K handle is about 7 ms on the iPhone**, over
  the 5 ms target; recall is then 1.7 ms warm. Most of the first recall is
  decrypting the vector column, and PERF-2 works on it.
- On iOS, closing a store for the background takes 12.8 ms, and the next
  call's reopen 10.2 ms.
- **The iOS release checks passed on the device:**
  - no `0xdead10cc` with the store in an App Group container, both when
    the app's work stops in the background and when it keeps writing;
  - the protection class is `completeUntilFirstUserAuthentication` on
    the file and its directory.
- **Android:** the emulator only (4 KB and 16 KB page images); no device
  run yet.

### Added: samples, CI and releasing

- **The sample apps** (`examples/mobile/`), built against the local
  packages:
  - **iOS (SwiftUI, XcodeGen):** a notes demo on Apple's `NLEmbedding`
    (with a labelled fallback where its model isn't on the device); the
    Benchmark screen; and the background test, in two modes, with the
    protection class shown.
  - **Android (Compose):** the same demo with a labelled demo embedder,
    the Benchmark, and a self-test for the R8-minified release build.
  - `examples/mobile/README.md` is the run sheet for the device checks.
- **CI:**
  - a `swift` job: `swift test` on macOS, the TestHost suite on an iOS
    simulator, the iOS sample, and the size report;
  - a `kotlin` job: the `.so` files with 16 KB and 5 MB gates, the JVM
    tests, the AAR, `publishToMavenLocal` with a POM check, and the
    Android sample's R8 release APK with `zipalign -c -P 16`;
  - an `android-emulator` workflow, nightly and on tags: the instrumented
    tests and the sample's self-test, on API 35 `x86_64` at 4 KB and 16 KB
    pages, failing if no tests ran;
  - `msrv-uniffi`, mobile target builds, and `cargo deny --workspace`
    (MPL-2.0 for UniFFI, ISC for `libloading`).
  - **Gradle wrappers** (Gradle 9.6.1, checksums pinned) are validated in
    CI.
- **Releasing:**
  - `release.yml` now publishes the Swift package and the Android library
    after the engine;
  - a manual run is a dry run that publishes nothing;
  - `RELEASING.md` is the checklist, with the credential renewal dates.

## [0.11.0] — 2026-11-08

FMT-9: the on-disk format is v9. New files are v9; v8 files keep opening
and writing as v8 until you run `mnemo compact`. v0.10 and earlier can't
open v9 files, so upgrade every tool that reads a file before compacting
it. Measured with `examples/device_budget.rs` on an Apple M1 Pro (384-dim
vectors, ~300 bytes of text); full numbers in
`test/scripts/perf_v0.5.0.json` (`device_budget_v0_11_0`, marked
`remeasured`).

### Changed — the on-disk format is v9 (FMT-9)

**New files are v9.** The format details are under the 9a–9f items below;
in short, a 100K-memory file is about 1.5 KB per memory instead of about
8.7 KB, durable writes and warm recall are faster, and recall can match
exact identifiers.

**Upgrading (9f):**
- **v8 files keep working.** They open and write as v8, so v0.10 and
  earlier can still read them. `mnemo info` and `mnemo about` print a
  hint to upgrade.
- **`mnemo compact <file>` upgrades a file to v9** (`Mnemo::compact_file`
  in Rust, `compact_file` in Python). **Upgrade every tool that reads the
  file before you compact it:** v0.10 and earlier can't open v9, and
  report `unsupported .mnemo format version 9`. Compaction keeps every
  live memory and the result cache, drops past snapshots (as before), and
  stores vectors as fp16 (see 9b.1).
- `mnemo compact --format v8` (Rust `Mnemo::compact_file_to(path,
  passphrase, 8)`) compacts and keeps v8, for one more release. v0.12
  makes v8 read-only.
- A file newer than v9 now reports `unsupported .mnemo format version N:
  this build opens v4 to v9; a newer file needs a newer mnemo-engine`
  (the old message said "supports v1").
- `Stats::format_version` (Python `stats()["format_version"]`) reports a
  file's format.
- The `MNEMO_DEV_FORMAT` development switch is gone.
  `MnemoConfig::format_version` (hidden) stays: `0` is v9, and `8` makes
  a v8 file.

- **9a skeleton.**
  - A v9 header that fits in 512 bytes. The seal now covers every byte of
    it, including the dimensions, flags, KDF parameters and salt.
  - A quarantined free list, so v9 files reuse the pages of deleted and
    overwritten records and of superseded catalog, index, manifest,
    cache-directory and WAL runs. A page is reused only once the
    transaction that freed it is durable and no retained snapshot is older
    than it.
  - The writing transaction's generation is now bound into every v9 page's
    AAD, so putting back a reused page's old ciphertext fails
    authentication.
  - A key-slot run for Phase 13.2.
  - Each writable session takes one small header-only commit before its
    first v9 write.
- **9b.1: the v9 catalog row and the fp16 vector column.**
  - v9 records no longer carry their vector. Vectors live in a column of
    fp16 entries (10 per page at 384 dims), which stays resident while it
    fits `Mnemo::set_vector_cache_budget` (default 96 MiB) and is read
    through the page cache above that.
  - Catalog rows carry the kind, flags, type, thread, key and agent hashes,
    `created_at` and `importance`. Recall scores candidates from the rows
    and the column, and decrypts only the hits it returns.
  - `get()` and `recall()` return fp16-rounded vectors (about 1e-3
    relative error) unless the file is created with
    `MnemoConfig::store_float_vectors`.
  - v9 files under `V9_ANN_MIN_FACTS` (20K) facts use an exact scan and
    build no ANN index.
- **9b.2: packed record pages.**
  - v9 records share pages: a slot directory on each 8 KB page. Records
    over a page own whole pages, as before.
  - Each commit folds pages under 3/4 full into its new pages.
  - Thread turns are chunked at 7,900 bytes on v9, so a chunk fits one
    page.
  - At 100K memories a v9 file takes 1.8 KB per memory (v8: 8.7 KB). Warm
    recall is 2.5 ms (v8: 8.6 ms), and an open handle's RSS is about 112 MB
    with the vector column resident.
- **9c.1: commits.**
  - On v9, page runs longer than two pages (a large catalog or the index)
    are written in place and fsynced before the commit instead of going
    through the WAL, so the WAL stays at 64 KiB.
  - Free runs at the end of the file are truncated once reusable.
  - Snapshot retention defaults to the newest 16 plus any from the last 24
    hours, never pinning more than a quarter of the file (or 1 MiB). An
    explicit `set_max_snapshots(n)` keeps exactly `n`.
  - Restoring past the window names it.
- **9c.2 and 9c.3: deltas.**
  - On v9 a commit writes only the catalog rows it changed, and only the
    ANN index changes it made, as small delta runs. Each chain is folded
    into a new base at 64 runs or a quarter of the base.
  - Deleted rows are dropped from the catalog when a new base is written.
  - The index is never stale after a crash: the every-64-commits rule
    applies to v8 only.
  - At 100K, a durable write takes 15 ms (v8: 27 ms) and the file 1.45 KB
    per memory.
  - Under the default retention, a very small file keeps about its last
    20 commits of history, since the 1 MiB pin floor fills that fast. Set
    `set_max_snapshots(n)` to keep exactly `n`.
- **9d: hybrid recall (Phase 2), v9 files.**
  - `RecallRequest::keywords(..)` adds identifiers or exact terms to match
    (a version, a PR number, a function name). Their BM25 scores, divided
    by the query's best, are added to the similarity with weight
    `keyword_weight` (`DEFAULT_KEYWORD_WEIGHT` 0.5).
  - `RecallRequest::keywords_only(..)` recalls by keyword with no vector
    or embedder.
  - Pass identifiers, not the question: the vector covers its meaning.
  - On ranking_v2's Phase 6 identifier queries: pr_exact 0.2 → 1.0,
    release_exact 0.8 → 1.0, hit@1 0.567 → 0.767. Recall without keywords
    is unchanged.
  - **Surfaces:** CLI `recall --keywords "<terms>"` (`--text` without an
    embedder is keyword-only on v9; with one it stays vector-only), Python
    `recall(..., keywords=, keyword_weight=)`, Node `keywords`, and MCP
    `recall`'s `keywords`.
  - The v9 index run carries a layout byte; a layout this build doesn't
    know is treated as no index.
  - First recall at 100K is about 120 ms, up from about 95 ms in v0.10.
    Partition-major index loading (PERF-2) is planned.
- **9e: compressed thread turns, v9 files.**
  - v9 thread-turn records can be stored zstd-compressed (level 3, before
    encryption) when that saves at least an eighth. Each record is its
    own frame, with no dictionary and nothing shared with any other
    record. Facts, essence items and cache entries aren't compressed, and
    v8 files never are.
  - **Compress when cold, by default.** A turn is written plain and
    compressed once it's older than 7 days (by its `created_at`): each
    commit compresses up to 256 such turns. `compact_file` compresses
    every turn, and so does a vacuum that moves one. A turn already past
    the cutoff when it's ingested (an imported archive) is compressed at
    write. `Mnemo::set_turn_compress_after(secs)` (Python
    `set_turn_compress_after`) changes the cutoff for one handle; `0`
    compresses every turn at write.
  - **zstd is now a required dependency** (`zstd` 0.13.4, the engine's
    first C dependency, through `zstd-sys`; about 0.46 MB of stripped
    library size). CI cross-builds the library for `aarch64-apple-ios`
    and `aarch64-linux-android`. The MSRV stays 1.75: `Cargo.lock` pins
    `jobserver` 0.1.34, since 0.1.35 needs Rust 1.85. A project that
    depends on `mnemo-engine` and builds with Rust 1.75–1.83 should run
    `cargo update -p jobserver --precise 0.1.34` once. Cargo before 1.84
    doesn't pick dependency versions by `rust-version`.
  - **Faster first thread read.** A fresh handle no longer decodes every
    turn in the file to build its caches. Turns are decoded per thread
    the first time that thread is used, and `about()` and essence never
    decode turns. On 10K facts plus 50K turns, the first thread read on a
    fresh handle drops from about 390 ms to about 16 ms.
  - **On that thread-heavy file** (`examples/thread_profile.rs`):
    compacted, it's 33% smaller (280 → 188 MB, 5.6 → 3.8 KB per turn).
    Recent turns read and ingest at the uncompressed speed. Reading back
    a compressed 500-turn thread (about 1.7 MB of text) takes about 6.8 ms
    instead of about 4.4 ms. Fact-only files don't change.
  - A compressed record must state its decompressed size, at most
    64 MiB; anything else is refused as malformed.
  - A file that isn't written to again keeps its aged turns plain until
    its next write or compaction (only writing commits do this work, so
    idle flushes stay no-ops).
- **9f: v9 becomes the default** (see "Upgrading" above).
  - **v9 index defaults:** an unpinned recall on v9 reranks at least
    `V9_RERANK_PER_HIT` (50) × `top_k` candidates (500 for `top_k` 10),
    or the index's own auto depth where that's deeper (above 100K). PQ
    subspaces stay at `dims / 4` (96 at 384 dims), the default since
    v0.6. v8 is unchanged. The v9 index is trained on fp16 vectors; at
    the shipped default cells, recall@10 against v8 is 0.994 vs 0.932
    at 20K, 0.974 vs 0.966 at 50K and 0.978 vs 0.982 at 100K, at 1.0 /
    1.9 / 3.5 ms per query (v8: 1.6 / 3.7 / 7.4 ms).
  - **Fixed: v9 commits no longer rescan the file for keyword search.**
    Each write used to rebuild the BM25 document stats from every row and
    reload every segment's dictionary at the next commit, which cost about
    9 ms per commit at 100K memories. Both are now kept current
    incrementally. A durable single write at 100K is about 16.5 ms
    (it was about 23 ms during FMT-9 development; v0.10 on v8: about
    28 ms). A batch of 100 is about 31 ms.
  - The first recall on a fresh handle at 10K memories (no ANN index on
    v9 below 20K) is about 9 ms on the M1 Pro, down from about 11 ms in
    v0.10. Most of it is filling the in-memory vector column the first
    time (decrypting its pages); making that lazier is planned (PERF-2).
  - Fixed: after a v9 index base in a layout this build doesn't know
    loaded as "no index", `build_index` and `drop_index` now also free
    its delta runs (they were left unreferenced until compaction).
  - Python: `recall_text(..., keywords=, keyword_weight=)` (hybrid recall
    from text, as in `recall`) and `set_vector_cache_budget(bytes)`.
  - The DUR-1, SEC-1, FIX-1 and integration suites run on both formats,
    and CI opens, writes and compacts a file built by the published
    v0.10.0 CLI.

### Fixed

- `mnemo demo` failed with `Locked` on its reopen step (since v0.4.0): it
  now drops the handle before reopening. `close()`'s docs note that the
  file and its lock are held until the handle is dropped (R-005.1).

## [0.10.0] — 2026-11-07

PERF-1, the first release of the on-device track: size and speed, with no
file format change. v0.10.0 files open in v0.9.x and earlier v8 readers.
Measured with `examples/device_budget.rs` on an Apple M1 Pro (384-dim
vectors, ~300 bytes of text, IVF+PQ index); full numbers in
`test/scripts/perf_v0.5.0.json` (`device_budget_v0_10_0` against the P-0
`device_budget` baseline, marked `remeasured`).

| at 100K memories | v0.9.1 | v0.10.0 |
|---|---|---|
| Open (fast KDF) | 384 ms | **9 ms** |
| Open with a raw key | — | **9 ms** (vs 23–25 ms with the secure passphrase KDF) |
| Single durable write | 449 ms | **26–28 ms** |
| File growth per single write | 20.8 MB | **3.4 MB** |
| Warm recall (median) | 23–27 ms | **8.4–8.8 ms** |
| RSS of one handle after 1,000 recalls | 115–158 MB | **34–54 MB** |

Recall@10 (`ann_recall_grid_v2`, every cell) and ranking_v2 hit@1 are
unchanged.

### Changed

- **Opening no longer reads the WAL region.** Recovery checks the first
  frame header and stops when its transaction is already checkpointed;
  before, every open read, checksummed and copied the whole region (26 MB
  at 100K) to discard it. The CRC-32 is now table-driven (slice-by-8),
  bit-identical to the old one, which also speeds every commit.
- **The ANN index is persisted every 64 commits or 1,000 changed vectors,**
  and on `close()`, the new `Mnemo::flush_index()`, a build/rebuild/drop,
  and snapshot restore, instead of on every flush. A plain flush rewrites
  only the catalog. Records written since the persisted index (found by
  page order, so updates count too) are re-assigned when it's next loaded,
  and deleted ids are pruned. `INDEX_PERSIST_EVERY_COMMITS` and
  `INDEX_PERSIST_EVERY_CHANGES` are exported. The MCP server closes the
  file on stdin EOF, so the index is persisted then.
- **The ANN index loads on first use** (the first recall, `stats()`, or a
  flush once 1,000 records are newer than it), not at open. `has_index()`
  is true for a persisted, unloaded index.
- **Turns, essence items and thread links stay out of the ANN index**
  (R-004.2). `build_index` indexes facts only, and an index persisted by an
  earlier version is pruned on load. A recall whose filter pins
  `_mnemo.thread` scans that thread's records exactly; one restricted to
  those kinds skips the index.
- **One lazy handle scan** builds the key-slot, superseded, essence,
  onboarding and thread caches, which `put` and `delete` then keep current.
  Warm `about()` + `about_essence()` + `essence()` take 0.2 ms at 100K, and
  ingesting one turn takes 0.008 ms with no full scan (it was two full
  scans per call). The first such call on a fresh handle still decrypts
  every record once (≈ 1 s at 100K); `set_embedder` triggers it, because
  it reads the manifest through `about()`.
- **Smaller in-memory maps:** the id → catalog-row map is a 4-byte-per-slot
  table and the ANN assignment a compact `u128 → u32` map (8.6 → 3.1 MB at
  100K).
- **The page cache default is 1024 pages (8 MiB), down from 8192 (64
  MiB).** At 10K and 100K memories the old cache was most of a handle's RSS.
  Workloads that rerank many candidates over a file that fits in memory can
  raise it with `set_cache_capacity` (at 10K, the 500-rerank grid cells
  take about 4.8 ms instead of 2.7 ms at the new default).
- **The PQ shortlist scan** sums a flat distance table with four unrolled
  accumulators (the default 100K grid cell: 10.65 → 6.97 ms).
- **`delete` and `update` keep the 12.1 key caches** instead of dropping
  them.

### Added

- **Raw-key databases (R-004.5):** `Mnemo::create_with_key`,
  `open_with_key`, `open_read_only_with_key`, `rekey_with_key`,
  `compact_file_with_key` and `generate_key`, for 32-byte keys held by an
  OS keychain. The header records the Argon2id floor (`KdfParams::raw_key`,
  8 KiB, one pass), so opening skips the KDF cost. Python:
  `mnemo.open_with_key(path, key, dimensions=None, read_only=False)`,
  `mnemo.generate_key()` and `db.rekey_with_key(key)`. `KdfParams` derives
  `PartialEq` and `Eq`.
- **`examples/device_budget.rs`** (P-0): disk per memory by part, RSS of one
  handle, open, first and warm recall, durable writes and their file
  growth, the `about`/essence and ingest caches, and raw-key open, at
  1K/10K/100K. Each phase runs in its own process; `--only` and `--sizes`
  pick a subset.
- **`.github/workflows/size.yml`:** a manual job reporting the stripped
  Python extension and CLI sizes on arm64 Linux and macOS.
- `ann_recall_grid_v2` honours `ANN_GRID_OUT=path` to write its block to a
  scratch file.

### Fixed

- **CLI `recall` lock fallback (R-004.4):** the "running read-only" notice
  printed even when the read-only open then failed. It's printed only after
  that open succeeds.

## [0.9.1] — 2026-11-07

PR 12.7d: the gaps left in Phase 12.7, found in the v0.9.0 catch-up and
verification. No file format change.

### Changed

- **`commit_deltas` embeds.** Facts may now omit `vector`: every fact
  `content`, every essence `Add` / `AppendTimeline` text and every
  archive turn in a batch is embedded with the registered embedder in
  **one** `Embedder::embed` call, before the vectors are checked. This
  makes the MCP `commit_deltas` tool usable from a model, which can't
  produce vectors. In Rust, a fact with an empty `vector` means "embed
  `content`". With no embedder, a text-only fact (or a turn to archive)
  is still an error.
- **Stricter `commit_deltas` gate.** Before anything is written, the
  batch now also checks that every essence `Update` / `Resolve` /
  `Remove` targets a live essence record it can apply to (not a missing
  id, a plain memory, a timeline entry for `Update`, or an id removed
  earlier in the same batch), and that every supplied or embedded vector
  is finite and non-zero. Previously these failed half-way through the
  writes, leaving part of the batch staged.
- **`thread_export` returns the ingest shape.** Python `db.thread_export`
  and the new MCP `thread_export {thread}` tool return
  `[{turn_id, role, content, timestamp}]`, one entry per turn in order
  (a long turn's chunks joined), plus `sha256` and `original_length` on
  a truncated tool result. `db.ingest_thread(t, db.thread_export(t))`
  adds nothing. Rust gains `Mnemo::thread_export_turns` and
  `ExportedTurn`; `Mnemo::thread_export` still returns raw records.
  Python callers of v0.9.0's raw-dict `thread_export` need updating.
- **`about` carries the project essence.** `Mnemo::about_essence()` (and
  Python `db.about_essence()`) returns the project essence render at the
  default budget, or `None`. `mnemo about` prints it after the manifest
  and onboarding memories (`"essence"` in `--format json`), and the MCP
  `about` tool appends it as a final `{"kind": "essence", "render"}`
  element. `about()` itself still returns records.

### Fixed

- **`mnemo thread export` kept the wrong order.** It grouped turns by
  `turn_id` in a sorted map, so the JSONL came out in `turn_id` order
  rather than conversation order. It now uses the shared seq-ordered
  export.
- **`TurnPolicy::ExpireAfter` stamped old turns.** It set the TTL on every
  record whose `turn_id` was in the batch, including turns that were
  already archived and skipped. The TTL is now set only on the records
  the batch writes.

### Tests and benches

- An atomicity property test for `commit_deltas` (random valid and
  invalid batches, plus write failpoints: a rejected batch stages
  nothing, a torn flush lands on the pre or post state), an end-to-end
  MCP test (essence ops, a text-only `commit_deltas` through an
  `--embed-cmd` stub, `thread_ingest`, `thread_start`, the new thread's
  render, `thread_export`, `about`), a one-embed-call-per-batch check,
  and export round-trip and `about_essence` tests in Rust and Python.
- New `benches/thread.rs`, recorded as `remeasured` in
  `test/scripts/perf_v0.5.0.json` (`speed_v0_9_1`), M1 Pro, canned
  in-process embedder: ingest **≈31,000 turns/s** (1,000 turns in 32 ms),
  essence render over 1,000 items **6.3 ms**, `about()` +
  `about_essence()` with 1,000 project items **6.1 ms**.

### Not published

- **`mnemo-node` stays unpublished** (0.9.0 and 0.9.1). The Node binding
  waits for Phase 5 (npm).

## [0.9.0] — 2026-11-07

Phase 12.7 ships: thread archive (12.7a), essence + status-record core
(12.7b), continuation + atomic batch write (12.7c). No on-disk format
bump — v0.9.0 files still open under v0.7.x and v0.8.x readers; new
metadata lives entirely in the reserved `_mnemo.*` namespace.

### Fixed — default recall excludes every thread layer

Default recall now skips `_mnemo.kind = "essence"` and
`"thread_link"` records as well as `"turn"`. Essence items are read by
scope through the render, and link markers carry a sentinel vector
that could surface as junk hits. Opt in as before with any `_mnemo.*`
filter term, for example `_mnemo.kind` equality or `$in`.

### Added — PR 12.7c: continuation + commit_deltas

**New thread, same experience.** Phase 12.7c makes two things routine
for long-running agents: starting a successor thread that still
remembers where the prior one left off, and shipping a session-end
burst of updates in one atomic call.

**Continuation (`thread_start --from`).** `Mnemo::thread_start(new,
from)` writes a `_mnemo.kind = "thread_link"` marker record carrying
`_mnemo.continues = <from>`. A subsequent `essence(scope =
Thread(new))` discovers the link, pulls the prior thread's open
items, its `next` section and the last ten timeline entries, and
renders them ahead of the new thread's own essence under a
`## continued from \`<from>\`` header. No format bump: the marker
lives in the reserved `_mnemo.*` metadata namespace, so v0.9.0 files
open unchanged under v0.7.x and v0.8.x readers.

**`commit_deltas` (atomic batch write).** `Mnemo::commit_deltas(batch)`
takes a `CommitBatch { facts, essence_ops, turns, thread_id,
turn_policy }` and applies all three in one call with a strict
validate-everything-before-staging gate: a single dim-mismatched
vector, oversized essence item, or turns-without-thread-id fails
the whole batch with no record written. On success the apply order
is facts (12.1 keyed or plain) → essence ops (12.7b) → turns (12.7a
archive), followed by a single `flush()`. `TurnPolicy ∈ {Archive,
ExpireAfter(ttl_secs), Drop}` decides what happens to the batch's
turns.

**Surfaces:**
- **Rust:** `CommitBatch`, `CommitReport`, `EssenceOp`,
  `EssenceOpKind`, `KeyedMemory`, `TurnPolicy`,
  `CONTINUATION_TIMELINE_ENTRIES`, `MNEMO_META_CONTINUES`,
  `MNEMO_META_KIND_THREAD_LINK` all exported from the crate root.
- **CLI:** `mnemo thread start <file> --new <id> --from <id>` writes
  the link record; `mnemo essence <file> --thread <id>` then pulls
  the continuation prelude automatically.
- **MCP:** `thread_start {new, from}` → `{id}` and
  `commit_deltas {facts?, essence_ops?, turns?, thread_id?,
  turn_policy?, turn_policy_ttl?}` → counts summary. Facts must
  carry `vector` fields (there is no server-side embedder for
  batch writes).
- **Python:** `db.thread_start(new, from_)` returns the link-record
  ULID; `db.commit_deltas(batch_dict)` returns a counts dict
  mirroring `CommitReport`.

**Tests.** New integration tests cover the link-record marker shape,
the continuation render (previous `open`, `next`, last-N timeline
appearing alongside the new thread's items), the validation gate
(a dim-mismatched fact fails the whole batch atomically), the
happy-path end-to-end (facts + essence ops + turns in one call,
with the essence item rendered and the turn archived), the `Drop`
policy discarding turns, and the thread-id-required guard.

### Added — PR 12.7b: status-record core + essence (timeline + sections + render)

**Essence is the continuous flow of a working thread** — intent,
conventions, decisions, open problems, next step, lessons learned
— plus an append-only milestone timeline. Lives in the same file as
memories and thread-archive turns, under the `_mnemo.kind =
"essence"` reserved metadata kind. The render reuses the Phase 12.8
budget code so a thread's essence loads into a fresh session's
context deterministically and within a byte cap.

**New Rust API:**
- `EssenceSection::{Intent, Conventions, Decisions, State, Open, Next,
  Lessons, Timeline}` + `EssenceScope::{Thread(id), Project}` +
  `essence_status::{OPEN, RESOLVED}`.
- `Mnemo::essence_add(scope, section, text, refs)` — adds a section
  item at status `open`. ≤ 280 bytes; rejected (not truncated) over.
- `Mnemo::essence_append_timeline(scope, text, refs)` — append-only
  milestone entry. ≤ 600 bytes; rejected over.
- `Mnemo::essence_update(id, text, refs)` — in-place text edit for a
  section item; timeline entries reject this with "append-only".
- `Mnemo::essence_resolve(id)` — `open → resolved` transition. Writes
  a new `_mnemo.status_history` entry. Idempotent.
- `Mnemo::essence_remove(id)` — soft-delete (compact reclaims space).
- `Mnemo::essence(scope, max_bytes)` — deterministic markdown render.
  Fixed section order (intent → conventions → decisions → state →
  open → next → lessons → timeline). Each section gets a budget
  proportional to its position; timeline folds its tail into
  `+N earlier milestones` when the budget runs out. Ends with an
  archive pointer (`mnemo thread export …` / `recall --thread …`).

**Status-record core (reused by Phase 13 for tasks + findings).** The
new `_mnemo.status` + `_mnemo.status_history` keys ride with any
record kind that has a lifecycle. v0.9.0 ships the essence
transition table (`open → resolved`) and declares the task
(`queued → active → ready → done | blocked`) and finding
(`open → {accepted | deferred | rejected | needs-user} → verified`)
tables as `TASK_TRANSITIONS` / `FINDING_TRANSITIONS` constants —
Phase 13 uses them unchanged.

**Surfaces:**
- **CLI:** `mnemo essence <file>` with subcommands
  `render [--thread X | --project] [--budget N]`,
  `add --section S --text T [--thread X | --project] [--refs r1,r2]`,
  `append --text T [--thread X | --project]`,
  `update ID --text T`, `resolve ID`, `remove ID`.
- **MCP:** ONE `essence {op, thread?, project?, section?, id?, text?,
  refs?, budget?}` tool, with `op ∈ {add, append, update, resolve,
  remove, render}`. Tool description tells the model when to call it
  ("when the goal, a decision, an open problem, the next step or the
  user's way of working changes, and append a timeline entry at each
  milestone"). Single tool keeps client tool lists small.
- **Python:** `db.essence_add(section, text, …)`,
  `db.essence_append(text, …)`, `db.essence_update(id, text, …)`,
  `db.essence_resolve(id)`, `db.essence_remove(id)`,
  `db.essence(thread=..., project=..., budget=6144)`.

**Tests.** 7 new integration tests cover the add + render round-trip,
timeline-cap rejection at 601 bytes, section-cap rejection at 281
bytes, timeline update is an error, `open → resolved` transitions
status + appends status_history, render budget enforces fold-tail
behavior, and project vs thread scope isolation.

### Added — PR 12.7a: thread archive (ingest / export / forget)

**The backup layer for long working threads.** Every turn of a
transcript lands as an `Episodic` record with `_mnemo.kind = "turn"`
+ `_mnemo.thread = <id>` + `_mnemo.seq` + `_mnemo.role` +
`_mnemo.turn_id`. The archive is encrypted at rest like any other
record, excluded from default `recall`, and queryable through the
12.6 filter when an agent wants drill-down ("what did we say about
the V2 decision?") or through `recall --thread <id>`.

**New Rust API:**
- `Mnemo::ingest_thread(thread_id, turns)` — batched embed, idempotent
  per `turn_id`. Chunking at 8 KB (`THREAD_TURN_CHUNK_BYTES`) for
  non-tool turns; truncation at 16 KB (`THREAD_TOOL_RESULT_TRUNCATE_BYTES`)
  for `role == "tool"` with `_mnemo.sha256` + `_mnemo.length` capturing
  the original. Returns an `IngestReport { added_records,
  skipped_existing_turns, chunked_turns, truncated_turns }`.
- `Mnemo::thread_export(thread_id) -> Result<Vec<Memory>>` — records
  in `_mnemo.seq` then `_mnemo.part` order.
- `Mnemo::thread_forget(thread_id) -> Result<usize>` — soft-delete
  every `_mnemo.kind = "turn"` record in the thread; compact later
  to reclaim space.
- `TranscriptFormat::{JsonlGeneric, ClaudeCodeJsonl}` + `read_transcript`:
  parse a generic one-object-per-line JSONL shape or Claude Code's
  `~/.claude/projects/<p>/<s>.jsonl` (walks `type: "user"` / `"assistant"`
  messages, flattens `content` blocks — text verbatim, `tool_use` /
  `tool_result` / `image` rendered as `[tool_use name=Bash]` /
  `[tool_result ok] …` / `[image]`; skips unknown `type` lines so new
  upstream types don't break ingest).

**Default recall now excludes turn records.** A caller opts in to
seeing them by adding any `_mnemo.*` term to the 12.6 filter —
equality, `$in`, `$exists`, or a range on `_mnemo.thread` /
`_mnemo.kind` / `_mnemo.seq`. The hot path checks `Filter::
mentions_mnemo_meta()` once per request.

**Surfaces:**
- **CLI:** `mnemo thread ingest <file> --thread <id> --transcript <path>
  [--format jsonl|claude-code-jsonl] --embed-cmd … --embed-name …`,
  `mnemo thread export <file> --thread <id> [-o out.jsonl]`,
  `mnemo thread forget <file> --thread <id>`.
- **MCP:** `thread_ingest {thread, transcript_path, format}` tool,
  returning `{added_records, skipped_existing_turns, chunked_turns,
  truncated_turns}`.
- **Python:** `db.ingest_thread(thread_id, turns)` (turns is
  `list[dict]` with `turn_id` / `role` / `content` / optional
  `timestamp`), `db.thread_export(thread_id) -> list[dict]`,
  `db.thread_forget(thread_id) -> int`.

**Privacy.** Transcripts can carry pasted secrets. Everything is
encrypted at rest; `thread forget <id>` plus `compact_file` is the
documented permanent-removal path. Only synthetic fixtures live in
the test tree — the Claude Code parser is validated against
hand-crafted JSONL that mirrors a real `.jsonl` without carrying
any real transcript content.

**Tests.** Integration suite grows by six: round-trip
(`thread_ingest_then_export_round_trip_for_short_turns`), idempotence
(`thread_ingest_is_idempotent_per_turn_id`), chunking at 20 KB /
reassembly (`thread_ingest_chunks_long_non_tool_turns`), truncation
with sha256 + length (`thread_ingest_truncates_oversized_tool_results`),
default-exclusion + filter opt-in (`default_recall_excludes_turn_records`),
and scope-correct forget (`thread_forget_removes_only_archive_records_for_thread`).
Transcript parser unit tests cover the generic shape, Claude Code
skip-unknown behavior, and tool-use / tool-result flattening.

## [0.8.1] — 2026-11-06

**Patch release.** Fixes one usability bug landed in v0.8.0 and adds
two remeasured bench cells. No format change, no API shape change
except the additive `KeyScope` enum and the new `history_in` /
`shared` arguments.

### Fixed — PR 12.1.1: `history(key)` with default arguments now walks the matching slot

Pre-v0.8.1, `remember(key=K)` with no explicit agent wrote a *private*
record under agent `"default"`, but `history(K)` with no arguments
looked up the *shared* slot and returned an empty chain. The obvious
call silently found nothing. v0.8.1 makes `history`'s default slot
match the keyed `remember`'s default slot — the private slot of the
default agent — so `remember(key=K)` + `history(K)` round-trips
without any extra kwargs. The old shared-slot behavior is still
reachable, now explicitly:

* **Rust:** new `KeyScope::{Private(String), Shared}` + new
  `Mnemo::history_in(key, scope)` for the explicit form.
  `Mnemo::history(key, agent_id)` is preserved as the convenience
  shim and maps `agent_id = None` to `KeyScope::private_default()`
  (= `Private("default")`).
* **Python:** `db.history(key, agent_id=None, shared=False)`. Pass
  `shared=True` for the shared slot. `agent_id=...` together with
  `shared=True` is rejected with `ValueError`.
* **CLI:** `mnemo history <file> --key K [--agent A] [--shared]`.
  `--agent` + `--shared` conflict at parse time. No flags → default
  agent's private slot.
* **MCP:** `history` tool gains a `shared: bool` parameter;
  `shared` + `agent` together returns an `INVALID_PARAMS` error.

New regression tests across every surface:

* Rust: `history_default_slot_matches_remember_default_slot`,
  `history_in_shared_and_private_are_separate_chains` (in
  `mnemo/tests/integration.rs`).
* CLI: `cli_history_defaults_to_private_slot_after_keyed_remember`,
  `cli_history_rejects_agent_with_shared` (in
  `mnemo/tests/cli_smoke.rs`).
* Python: `test_history_default_slot_matches_remember_default_slot`
  (in `mnemo-python/test_mnemo.py`).

### Added — remeasured bench cells (lane A DISPATCH)

- `bench_open_latency_indexed_10k` and
  `bench_open_latency_indexed_100k` in `mnemo/benches/open.rs`:
  open latency on an indexed file at the 10K / 100K tiers. The
  numbers feed the lane-A README edit (Planner-A's handoff
  replaces the "open ~15 ms" line, which was KDF-only, with the
  full open-with-catalog-and-index number).
- The `bench_first_recall_fresh_handle_100k` cell added in v0.8.0
  was removed in v0.8.1. Running it alongside the 1M recall setup
  pushed the bench binary into swap on development machines, so the
  measurement is deferred to a dedicated investigation (PR MEM-1).
  The post-v0.8.0 fix is still covered by
  `fresh_handle_recall_hides_superseded_without_building_key_caches`
  in the integration suite — only the remeasured bench number is
  deferred.

## [0.8.0] — 2026-11-06

**Additive release.** Three PRs ship together, plus two lane-A
recall regressions fixed in the release gate (same commit as the
version bump):

1. **Fresh-handle recall no longer decrypts the whole file.** Pre-fix,
   `recall_budgeted` called `ensure_key_caches()` on every invocation,
   so the first recall on a fresh handle triggered a lazy scan that
   decrypted every live record (~1 s on a 100K-memory file). The lazy
   `superseded` set is now consulted only when a prior keyed op on
   this handle has already built it; the correctness case is covered
   by a slow-path `_mnemo.superseded_by` check on each decrypted
   record. Added `bench_first_recall_fresh_handle_100k` to the recall
   benches to track the post-fix number.
2. **Selective-filter widening uses `effective_defaults()`, not the
   caller's `None`.** Pre-fix, the widen step was gated on
   `req.n_probe.map(|n| n * 2)`, which stayed `None` for the default
   recall path and skipped straight to exact scan on moderately
   selective filters. Recall now widens from
   `IvfPqIndex::effective_defaults()` (the ANN-1.1 auto formulas),
   and falls through to exact scan only if the widened pass still
   can't satisfy `top_k`. New `RecallResponse.used_exact_scan: bool`
   makes the path observable on every call so callers can monitor
   ANN degradation / excess supersession.

The three feature PRs: — all three add *new*
query-time knobs without changing the on-disk format or any
pre-12.1 Rust / Python / CLI / MCP signature. Files written by
v0.8.0 open under v0.7.x; all v0.7.x callers compile and run
unchanged against v0.8.0. Upgrade-path summary:

* **12.1 Edit in place + keyed supersession:** new `update(id,
  patch)`, new `remember(..., key=K)` keyed-upsert path (NOOP on
  identical re-writes), new `history(key, agent)`. Superseded
  records drop out of default `recall` / `about` automatically.
  All new per-memory data lives under the reserved `_mnemo.*`
  metadata namespace, no format bump.
* **12.6 Filtered recall:** new `RecallRequest::filter(Filter)` with
  session + per-metadata-key conditions (`$eq` / `$in` / `$exists`
  / `$gte`+`$lte`). Reuses 12.1's widen-then-exact-scan logic, so
  a selective filter still returns `top_k` correct hits on an
  indexed file.
* **12.8 Budgeted recall:** new `RecallRequest::max_bytes(n)` + new
  `Mnemo::recall_budgeted(req) -> RecallResponse { hits, truncated }`.
  The pre-12.8 `Mnemo::recall(req) -> Vec<RecallResult>` is now a
  thin shim over `recall_budgeted` that discards the flag. Python
  and MCP wrap their responses as `{hits, truncated}` when
  `max_bytes` is set, and keep the bare list / array shape when
  it isn't.

Known limitations tracked for follow-up:

* `history_keep` (per-key retention cap) is named in the 12.1 spec
  and in `MemoryPatch` docs but **not implemented** — supersession
  chains are unbounded in v0.8.0. Scheduled for Phase 12.5 / Phase
  7.
* MMR diversity (`mmr_lambda`) **not shipped** — the ranking_v2
  harness doesn't have an MMR variant plumbed in, so the planner's
  "hit@1 drops by no more than 0.02" gate wasn't exercised. The
  budget loop in `recall_budgeted` is structured so a future PR can
  add MMR re-ranking before truncation.

### Added — PR 12.8: budgeted recall (`max_bytes`)

`RecallRequest::max_bytes(n)` caps the total UTF-8 bytes of the
`content` fields returned by one recall. Hits are dropped in rank
order once the running sum would exceed `n`. The top-1 hit is
**always** returned, even if it alone exceeds the budget — callers
that need a strict cap should also pre-size `top_k`. The budget
counts only `content` bytes so the number is identical across the
Rust / Python / CLI / MCP surfaces (no JSON or MessagePack envelope,
no metadata). English text runs roughly 4 bytes per BPE token.

**New Rust API:** `Mnemo::recall_budgeted(req) -> Result<RecallResponse>`.
`RecallResponse { hits: Vec<RecallResult>, truncated: bool }` — the
`truncated` flag is `true` iff the budget dropped at least one
hit. The pre-12.8 `Mnemo::recall(req) -> Result<Vec<RecallResult>>`
is now a thin wrapper that discards the flag, so every pre-12.8
caller stays source-compatible.

**Surfaces:**
* **Python:** `db.recall(..., max_bytes=N)` and
  `db.recall_text(..., max_bytes=N)`. Without `max_bytes` the return
  value is still a `list[dict]` (unchanged); with `max_bytes` it
  wraps as `{"hits": [...], "truncated": bool}`.
* **CLI:** `mnemo recall ... --max-bytes N`. The hit stdout format
  is unchanged; a trailing `"(truncated: hits dropped by
  --max-bytes; rerun with a larger budget or smaller --top-k to see
  more)"` line goes to stderr whenever the budget cut anything.
* **MCP:** `recall` tool gains `max_bytes` (positive integer). When
  set, the response is `{hits, truncated}` instead of the bare JSON
  array of hits, mirroring the Python shape.

**MMR (`mmr_lambda`) — deferred.** The DISPATCH gated the optional
MMR diversity knob on a ranking_v2 harness check ("hit@1 drops by no
more than 0.02"). The harness isn't wired for an MMR variant yet,
so I'm leaving MMR out of v0.8.0 per the planner's instruction
("otherwise leave it out and say so"). The budget code is already
structured so a future `recall_budgeted` can re-rank hits with an
MMR pass before truncating — the API knob can land in a later PR
after the harness run.

The essence render (12.7) is specified to reuse this same budget
code — it will call `recall_budgeted` directly or re-use the
`max_bytes` plumbing. No cross-PR coupling in v0.8.0.

**Tests.** 86 → 91 integration tests pass (5 new):
`budgeted_recall_without_max_bytes_matches_plain_recall`,
`budgeted_recall_drops_hits_past_budget`,
`budgeted_recall_always_returns_top_hit_even_over_budget`,
`budgeted_recall_truncated_false_when_everything_fits`,
`recall_wrapper_still_returns_hits_vec` (checks the shim keeps
pre-12.8 callers source-compatible).

### Added — PR 12.6: filtered recall

`RecallRequest::filter(Filter)` restricts candidates before scoring.
A `Filter` combines an optional `session_id` with a conjunction of
per-metadata-key terms:

* `Exists(key)` — `metadata[key]` must be present
* `Eq(key, value)` — strict JSON equality (numbers compare as f64 so
  `5` and `5.0` match)
* `In(key, [v1, v2, …])` — `metadata[key]` must be one of the listed
  values
* `Range { key, min, max }` — `metadata[key]` must be a number in
  `[min, max]` (either bound optional)

Supersession + 12.6 compose cleanly: a superseded record never survives
to the filter stage, and a filter-starved ANN shortlist reuses Phase
12.1's widen-then-exact-scan path so a selective filter still returns
`top_k` correct hits on an indexed file.

Surfaces across every binding:

* **Rust:** `Filter` / `FilterTerm` with a builder (`.metadata_eq`,
  `.metadata_in`, `.metadata_exists`, `.metadata_range`,
  `.with_session`).
* **Python:** `db.recall(..., filter={...})` and
  `db.recall_text(..., filter={...})` accept a MongoDB-shaped dict:
  ```python
  filter={
      "session_id": "sess-1",
      "metadata": {
          "area": "onboarding",
          "tag":  {"$in": ["a", "b"]},
          "notes": {"$exists": True},
          "score": {"$gte": 5, "$lte": 10},
      },
  }
  ```
* **CLI:** a repeatable `--filter` flag on `mnemo recall` with four
  shorthand forms (`key=value`, `key:exists`, `key:in=a,b,c`,
  `key:gte=NUM`, `key:lte=NUM`); plain values are parsed as JSON when
  they look like JSON, otherwise treated as strings. `--session` is a
  convenience for the `session_id` filter.
* **MCP:** a new `filter` object on the `recall` tool, same shape as
  the Python kwarg.

12.7 relies on this to select `_mnemo.kind` / `_mnemo.thread` on the
thread archive; nothing in v0.8.0 depends on it yet.

**Tests.** 80 → 86 integration tests pass (6 new:
`filter_metadata_equality_restricts_candidates`,
`filter_in_matches_any_listed_value`,
`filter_range_matches_inclusive_bounds`,
`filter_exists_requires_key_presence`,
`filter_session_id_only_returns_matching_memories`,
`filter_selective_still_returns_top_k_on_indexed_file` — the last one
runs a 4%-selective filter against a 1 000-memory indexed corpus and
asserts the result still carries `top_k=10` correct hits via the
widen-then-exact-scan fix).

### Added — PR 12.1: edit in place + keyed supersession

**Two new write verbs** on top of `remember`:

* **`Mnemo::update(id, patch)`** — edit a memory in place, preserving its
  ULID, `created_at` and access stats. A patch whose fields all equal the
  live record is a no-op; otherwise fields change and a `_mnemo.updated_at`
  stamp is added. A `content` change requires a matching `vector` (or use
  `update_text`, which re-embeds through the registered embedder) so text
  and embedding can't drift silently apart. `MemoryPatch` has optional
  `content`, `vector`, `importance`, `memory_type`, `metadata` (full
  replacement of user-visible metadata; reserved `_mnemo.*` keys are
  preserved), and `ttl_secs: Option<Option<i64>>` (outer `None` =
  unchanged, `Some(Some(s))` = set, `Some(None)` = clear).
* **`Mnemo::remember_keyed(memory, key)`** — upsert by `(scope_owner, key)`
  slot. `Private`-scope memories share a slot per `(agent_id, key)`;
  `Shared` memories share one slot per `key` across the file. The first
  keyed write to a slot is `Added`, a later write with different user
  content is `Superseded` (new record inserted, old record marked with
  `_mnemo.superseded_by` / `_mnemo.invalid_at`, both survive through
  `Mnemo::history(key, agent)`), and an identical re-write is `Unchanged`
  — returns the existing live ULID without writing. Retries, idempotent
  extractors, and session-end summaries that re-emit the same current
  fact no longer grow the supersession chain.

**Recall and about drop superseded records.** Before the first decrypt,
every recall checks a lazy in-memory `superseded` set (built once per
handle on first keyed op) and skips those IDs. `about()` filters the
same way. Superseded records remain in `memories()`, in snapshot history,
and in `history(key, agent)`.

**Short results on the indexed path, fixed.** Pre-12.1, filters (type,
agent, TTL, and now supersession) applied *after* the ANN shortlist
could return fewer than `top_k` hits on an indexed file. Recall now
widens `n_probe` / `n_rerank` 2× when that happens, and if the widened
shortlist would already cover half or more of the live non-superseded
records, it skips the ANN pass for an exact scan. This fix is
independent of supersession and also affects pre-existing type / agent
filtering.

**Surfaces** across Rust, Python, the CLI, and MCP:
* **Rust:** `Mnemo::update`, `Mnemo::update_text`, `Mnemo::remember_keyed`,
  `Mnemo::remember_keyed_text`, `Mnemo::history`. New public types
  `MemoryPatch`, `WriteOutcome`, and the reserved-key constants
  (`MNEMO_META_KEY`, `MNEMO_META_SUPERSEDES`, `MNEMO_META_SUPERSEDED_BY`,
  `MNEMO_META_INVALID_AT`, `MNEMO_META_UPDATED_AT`, `MNEMO_META_NS`).
* **Python:** `db.update(id, ...)`, `db.update_text(id, new_text, ...)`,
  `db.history(key, agent_id=None)`, plus a `key=` kwarg on
  `remember(...)` and `remember_text(...)`. A keyed write returns a
  `{"id": str, "outcome": "added"|"superseded"|"unchanged"}` dict;
  without `key`, `remember` still returns a bare ULID string.
* **CLI:** `mnemo update <file> <id> [--text ... --embed-cmd ... --embed-name ...] [--importance F] [--metadata '{...}'] [--ttl-secs N | --clear-ttl]`,
  `mnemo history <file> --key K [--agent A] [--format table|json|jsonl]`,
  and a new `--key K` on `mnemo remember`. Keyed `mnemo remember` prints
  `<ulid>\t<outcome>`.
* **MCP:** new `update` and `history` tools, a new optional `key`
  parameter on the `remember` tool. Tool descriptions steer callers
  toward `key` for facts that replace earlier ones. The `remember`
  response is now `{id, outcome}` with `outcome` =
  `inserted` (un-keyed) or `added`/`superseded`/`unchanged` (keyed).

**No on-disk format change.** All new per-memory data lives in
`Memory.metadata` under the reserved `_mnemo.*` namespace (R-001.10),
so a file written by v0.8.0 still opens under v0.7.x. The v9 format
bump (post-12.1) will promote these into typed catalog columns so the
lazy key-index + superseded-set scan goes away.

**`history_keep`** (retention per key) is named in the spec but
**deferred** to Phase 12.5 / Phase 7 — the supersession chain is
unbounded in v0.8.0.

**Dogfood.** `test/scripts/project_memory.py` gains `remember --key K`:
pass the same key on repeat runs to supersede the prior record, and an
identical re-emission is now a no-op. Scripts that key their writes get
`id\toutcome` on stdout instead of a bare ULID.

**Tests.** 73 → 80 integration tests (7 new: `update_in_place_preserves_id_and_created_at`,
`update_with_identical_patch_is_noop`, `update_content_without_vector_is_rejected`,
`remember_keyed_added_then_superseded_then_noop`,
`recall_drops_superseded_records`, `history_walks_the_supersession_chain_newest_first`,
`private_and_shared_keys_are_independent_slots`,
`file_written_with_12_1_opens_under_v0_7_layout`). No pre-12.1 test
changed behavior.

## [0.7.0] — 2026-11-06

**Breaking release.** Two import-surface changes ship together: the
Rust/Python library name became `mnemo_engine` (NAME-1), and the recall
scoring formula moved to scoring v2 (new scale for raw `score` values).
See each section below for migration notes. The CLI command (`mnemo`),
the `.mnemo` file extension, the on-disk format, and every Rust /
Python API signature are unchanged.

### Breaking — PR NAME-1: import name becomes `mnemo_engine` (no `mnemo` alias)

**The one-line Python migration:**

```python
import mnemo_engine as mnemo   # keeps every call site unchanged
# ...or, as the recommended end state:
import mnemo_engine
```

**Why.** The distribution name on PyPI and crates.io has always
been `mnemo-engine` — the plain `mnemo` name was already taken by
unrelated projects when we first published. The pre-v0.7.0
*library/import* name, though, was `mnemo` in both languages
(`use mnemo::...`, `import mnemo`). On Python that silently
collided with:

- PyPI `mnemo-db` 0.5.30 ("MCP-native memory database for AI
  agents"), an active project targeting the same audience, which
  installs a top-level `mnemo/` module. Installing `mnemo-engine`
  alongside wrote the same `site-packages/mnemo/` — and **pip
  doesn't warn**, so one silently clobbered the other depending on
  install order.
- PyPI `mnemo` 0.0.2, which also installs a `mnemo/` module.

On Rust, crates.io `mnemo` 1.0.0 (a terminal knowledge vault) also
holds the lib name `mnemo`; Cargo reports that clash loudly, but
it's still avoidable.

**v0.7.0 ends the collision by renaming the import name to
`mnemo_engine` and shipping no `mnemo` alias.** We considered a
pure-Python deprecation shim at `python/mnemo/__init__.py` that
would re-export `mnemo_engine` for the v0.7.x series. Dropped: as
long as our wheel wrote a top-level `mnemo/`, it kept clashing with
`mnemo-db` and `mnemo` 0.0.2 — exactly the collision the rename
exists to end. One short edit at every call site (`import
mnemo_engine as mnemo`) is cheaper than one more release of the
silent-clobber surface.

Unchanged on purpose: the CLI command (`mnemo`), the `.mnemo` file
extension, the product name MNemo, the MCP server key in client
configs, manifest metadata, and the on-disk format.

#### Python migration

Pick the form that fits your codebase:

```python
# Drop-in: keep every call site unchanged.
import mnemo_engine as mnemo
db = mnemo.open("agent.mnemo", pp, dimensions=4)

# Direct: the recommended end state.
import mnemo_engine
db = mnemo_engine.open("agent.mnemo", pp, dimensions=4)
```

`import mnemo` raises `ModuleNotFoundError` at v0.7.0 — there is
no shim.

#### Rust migration

```toml
# Direct new name — the recommended end state.
[dependencies]
mnemo-engine = "0.7"
```

```rust
use mnemo_engine::{Mnemo, Memory, MemoryType, RecallRequest};
```

Code that wants to keep `use mnemo::...` unchanged can rename the
dependency locally; this stays supported indefinitely because it's
a Cargo-side local alias, not a global namespace grab:

```toml
[dependencies]
mnemo = { package = "mnemo-engine", version = "0.7" }
```

#### What actually changed on disk

- `mnemo/Cargo.toml`: dropped the `[lib] name = "mnemo"` override.
  The lib now gets Cargo's default from the package name
  (`mnemo-engine` → `mnemo_engine`). `[[bin]] name = "mnemo"` is
  unchanged — the executable users type at the shell is still
  `mnemo`.
- `mnemo-python/Cargo.toml`: `[lib] name = "mnemo"` → `"mnemo_engine"`.
- `mnemo-python/src/lib.rs`: `#[pymodule] fn mnemo` → `fn mnemo_engine`.
- `mnemo-python/pyproject.toml`: switched to maturin's mixed
  Python/Rust layout (`python-source = "python"`, `module-name =
  "mnemo_engine"`). `python/mnemo_engine/__init__.py` re-exports
  the compiled extension; no `python/mnemo/` package (Option A).
- `mnemo/fuzz/Cargo.toml`: dep rename `mnemo` → `mnemo_engine`
  (local alias, not a crates.io change). Fuzz targets now write
  `mnemo_engine::__fuzz::...`.
- `mnemo/bindings/node/Cargo.toml`: same dep rename.
- Every `use mnemo::` in `mnemo/src/bin`, `mnemo/examples`,
  `mnemo/tests`, `mnemo/benches` → `use mnemo_engine::`.
- `test/scripts/project_memory.py` and
  `test/scripts/ranking_harness.py` moved to
  `import mnemo_engine as mnemo` so their call sites stay the
  same and no reference to the old top-level `mnemo` package
  remains.
- `AGENTS.md` + both `README.md` code blocks updated.

### Breaking — PR scoring v2: recall scoring formula + MCP tracking default

**TL;DR.** `db.recall(...)` and `db.recall_text(...)` return the same
set of memories, but each result's raw `score` now sits on a different
scale — anything comparing raw scores to a fixed threshold needs to
re-pick the threshold. Ranking quality on the bake-off corpus is higher
(MRR 0.9487 vs 0.8654 under tracking-off; drift 0 vs 5), the
no-op-but-measurable feedback-loop drift that the prior formula had is
gone, and MCP recall now feeds its own usage back into later queries
(flushed through the next mutating tool call, not per-recall).

#### What the scorer does now

```text
score = similarity
      + max(similarity, 0)
        · ( β · recency
          + γ · (importance − 0.5)
          + δ · tanh(access_count / 5) )

recency = exp( -ln(2) · age_secs / half_life_secs )
age_secs = now - memory.created_at
```

Four deliberate shape changes from pre-v0.7.0 (see the
`ranking_v2` block of `test/scripts/perf_v0.5.0.json` for the full
measurement; the harness is `mnemo/examples/ranking_v2.rs`):

1. **Similarity-gated bonuses.** Recency / importance / usage are
   multiplied by `max(similarity, 0)`, so a stale-but-off-topic memory
   can't ride recency past a semantically-on-point one. Pre-v0.7.0
   scoring was purely additive.
2. **Importance centered at 0.5.** A default-importance memory
   contributes zero importance bonus; importance only pushes a score
   up or down from the reference point (pre-v0.7.0: strictly additive,
   so default-importance memories always got `γ · 0.5` for free).
3. **Saturating usage.** `tanh(access_count / 5)` caps the feedback
   bonus — a heavily-returned memory stops accumulating weight past a
   plateau (~76% of asymptote at 5 uses, ~96% at 10). Pre-v0.7.0:
   `δ · ln(access_count + 1)`, unbounded.
4. **Recency reads `created_at`, not `accessed_at`.** A `recall` no
   longer bumps the recency score of its own results on later queries.
   Pre-v0.7.0 drift (top-1 flips between pass 1 and pass 5 under
   tracking): 5/13 queries on the bake-off corpus. Post-v0.7.0: 0.

#### New score scale (important for threshold-based callers)

The raw `RecallResult.score` sits on the cosine-similarity scale with a
small gated bonus added — for a normalized-embedding recall, typical
top-1 scores land in roughly `[0.5, 1.3]`, where pre-v0.7.0 they
clustered around `[1.0, 1.4]` because every memory got the additive
`β · recency + γ · importance + δ · ln(uses+1)` bonus added on top of
`α · sim` regardless of similarity. **Any caller comparing
`RecallResult.score` to a fixed cutoff must re-pick the cutoff.**
The *ranking* (ordering of results) is still the single thing recall
guarantees; `score` is advisory.

Known failure mode in the shipped scorer that none of the bake-off
candidates fix: on the `ranking_v2` fixture, the query
`"what did BP.1 ship?"` goes to `sup:lib_name:current` (the
"library renamed to `mnemo_engine`" memory) instead of the labeled
`recent:bp1` memory, across V0, V1, V2, V3, V4, V5, and
similarity-only. The rename-current memory has both high similarity
to "ship / release" phrasing and high importance (0.9), and the
BP.1 memory's embedding is slightly further from "what did BP.1
ship?" than the rename memory's. This is a retrieval/embedding
failure, not a scoring failure — no weighted combination of
(similarity, recency, importance, usage) over the shortlist that
cosine returns can fix it. Report only; the sitewide fix is a
better embedder or a hybrid-retrieval shortlist, which is out of
scope for scoring v2.

#### MCP tracking default

Recalls issued through the MCP server (`mnemo serve --mcp`) now
**track access** by default: a recall increments its hits'
`access_count` and updates their `accessed_at`, in memory. Pre-v0.7.0
MCP forced `track_access=false` on every recall. Why the flip: the
feedback-loop drift that made tracking risky before is gone (recency
no longer reads `accessed_at`), and the saturating-tanh usage term
caps how much a heavily-returned memory can accumulate.

Mechanics: the bump happens in-memory only (`accessed_at` /
`access_count` + `dirty_catalog = true`) — **recall itself does not
fsync**. Access stats reach disk on either (a) the next mutating MCP
tool call's exit path (`remember`, `forget`, `cache_put_semantic`,
`cache_get_semantic`-on-miss, etc. each end in `db.flush()`), or (b)
the MCP server's own shutdown flush when stdin closes — so a
read-only session that issued only recalls still persists its stats
on clean shutdown.

#### CLI tracking recall flush (R-001.4)

The default `mnemo recall` (without `--no-track`) always opened the
database read-write to bump access stats, but **never flushed before
exit**, so the mutation lived only in the subprocess's RAM and was
discarded at exit. Under v0.7.0's saturating `tanh(uses/5)` usage
term, that bug would have hidden every CLI recall from the scoring
formula. Both the `--query` / `--query-file` and `--text` branches
now `db.flush()` after a tracking recall; the fallback / `--no-track`
paths skip the flush (read-only handle).

The `--text` branch also gained the same `MnemoError::Locked`
read-only fallback that the vector branches got: when the exclusive
lock isn't available, it opens read-only + sets `track_access=false`
and prints the same one-line stderr note. Test:
`cli_smoke.rs::recall_text_falls_back_to_read_only_when_write_lock_held`.
Persistence regression test:
`cli_smoke.rs::recall_tracking_flushes_access_count_to_disk`.

#### CLI `recall` lock fallback

`mnemo recall <file>` defaults to opening read-write so it can bump
access stats. When that fails because another holder has taken a
shared or exclusive lock (e.g. a second concurrent `mnemo recall`, or
a long-running writer), it now falls back automatically to
`--no-track` read-only mode, prints one line to stderr —

```
mnemo: another writer holds the lock on <path>; running recall read-only with --no-track
```

— and exits successfully with the recall output on stdout.
Pre-v0.7.0: `MnemoError::Locked` and exit non-zero. See the
`cli_smoke.rs::recall_falls_back_to_read_only_when_write_lock_held`
regression test.

#### Python migration

The `recall` / `recall_text` signatures and `track_access` kwarg
default (`True`) are unchanged; the kwarg was already there.

The repo's dogfood runbook at `test/scripts/project_memory.py` was
updated to pass `track_access=False` on its own `cmd_recall` path:
the CLI operator re-queries the same planner/worker coordination
memories many times a day, and the saturation term is informative
only for real agent writes, not for how often the human greps the
memory. Projects using the Python binding should make the same
call about their own `recall` sites: default `True` matches an
agent actually learning from what it retrieves; override to `False`
for developer / tooling reads.

### Fixed — `perf_v0.5.0.json` `speed_v0_6_0` provenance note

Added a `remeasured` field + `remeasured_note` to the
`speed_v0_6_0` block in `test/scripts/perf_v0.5.0.json` listing the
two write benches that were actually re-run for v0.6.1 (the other
cells were copied verbatim from the v0.5.1 `speed_hw_aes` block
because no code touched them between v0.5.1 and v0.6.1, but the
copy was silent — easy to misread as fresh measurement).

## [0.6.1] — 2026-11-05

**Patch release.** Additive API + doc corrections; no behavior change
in any code path that already existed at v0.6.0.

### Added — PR BP.1 (`mnemo index --rebuild` + Python `rebuild_index()`)

The v0.6.0 upgrade note told users to run `mnemo index --rebuild` /
`db.rebuild_index()` so an index built under the pre-ANN-1
`pq_subspaces = dims/8` defaults would pick up the ANN-1.1 shipped
numbers (`pq_subspaces = dims/4` + size-aware `n_probe` / `n_rerank`).
Neither command actually existed:

- **CLI:** `mnemo index` only had `--drop`; `mnemo index <file>`
  without a flag already re-clustered under the current defaults,
  but the docs promised a dedicated `--rebuild` flag.
- **Python:** `db.build_index()` → `build_index_with(IndexConfig::
  default())` worked, but a direct `db.rebuild_index()` call raised
  `AttributeError`.

BP.1 adds the two user-visible commands. Both call the existing core
`Mnemo::rebuild_index` (added in ANN-1.1): re-clusters centroids +
retrains the PQ codebook under the current `IndexConfig::default()`
for the file's live vector count. Shipped behavior:

- **`mnemo index <file> --rebuild`** (CLI) — mutually exclusive with
  `--drop`; rejects a mix of `--rebuild` with explicit tuning knobs
  (`--partitions` / `--subspaces` / `--n-probe` / `--n-rerank`) with
  a clear error that points at the right command.
- **`db.rebuild_index()`** (Python) — releases the GIL during the
  k-means + PQ training (same pattern as `build_index`, same PY-1
  rules). Does not flush; call `db.flush()` to persist.

Three new tests in `mnemo/tests/cli_smoke.rs`
(`cli_index_rebuild_runs_rebuild_index`,
`cli_index_rebuild_rejects_tuning_overrides`,
`cli_index_drop_and_rebuild_are_mutually_exclusive`) plus
`test_rebuild_index_reclusters_under_current_defaults` in
`mnemo-python/test_mnemo.py`.

### Fixed — process house-keeping

- `mnemo/bindings/node/Cargo.toml` was still pinned at `0.5.2`
  (previous releases kept it in step). Bumped to `0.6.1` with the
  rest of the manifests.

### Measured — DUR-1 step 5 write benches

Re-ran `cargo bench --features benches --bench write` on an Apple
M1 Pro release build with hardware AES to close out DUR-1 step 5
(not done at v0.6.0 time). Numbers landed under the new top-level
`speed_v0_6_0` key in `test/scripts/perf_v0.5.0.json`, next to the
pre-DUR-1 `speed_hw_aes` block from v0.5.1 for an apples-to-apples
before/after. The DUR-1 CHANGELOG entry already explained the
change (steady-state flush drops from 4 fsyncs to 3 — the leased-
header fsync is gone; relocating flushes add one fsync for the
new `invalidate_region` call but gain crash-safety). The
`fsyncs_last_flush` field on `Stats` reports the per-flush count
at runtime.

**v0.6.0 ships five PRs in one minor bump** — the first is a user-
visible behavior change (ANN defaults), which is why it's a minor
and not a patch. Nothing else changes the API surface. Everything
below under `[0.6.0]` was previously under `[Unreleased]` and is
unchanged in content.

### Changed — PR ANN-1.1 (approximate index: query-time auto defaults, size-aware n_rerank)

Follow-up to PR ANN-1 (same `[Unreleased]` block). Two gaps the ANN-1
VERIFIED entry flagged, now closed:

**1. The ANN-1 fix now reaches v0.5.x-built indexes without a rebuild.**
`IvfPqIndex::query` previously defaulted to the `n_probe` / `n_rerank`
values stamped into the index at build time. Every v0.5.x build stamped
in the then-hardcoded `(8, 64)`, so after upgrading to v0.6.0 those
indexes kept running at ~0.40 recall@10 until a manual rebuild. ANN-1.1
adds a "legacy sentinel" rule inside `IvfPqIndex::effective_defaults`:
a stored `(n_probe, n_rerank)` of exactly `(8, 64)` is treated as "auto"
and both dials are recomputed from the live partition count + vector
count on every query. Any explicit `.n_probe()` / `.n_rerank()` passed on
the `RecallRequest` still wins. (Users who built a v0.6.0 index with an
explicit `IndexConfig { n_probe: 8, n_rerank: 64, .. }` get the sentinel
treatment too — acceptable because at the one regime where 8/64 is a
sensible pin, the auto formulas pick nearly-identical values.)

**`IvfPqIndex` keeps its exact v0.5.2 serialized shape** — no appended
fields, no format bump. The planner's R-001.10 standing rule
(2026-11-01) made this a hard requirement: rmp-serde 1.3.0's
positional decoder rejects extra array elements with
`Error::LengthMismatch`, so an appended `#[serde(default)]` field would
make v0.5.x readers fail to open any file produced by v0.6.0 — breaking
the "portable file across versions" guarantee. The sentinel approach
reaches the same outcome without touching the schema. Guarded by a new
test (`current_build_serializes_with_v0_5_2_field_count`) that catches
any future append at CI time.

**2. `n_rerank` scales with the live vector count.** Previously fixed
at 500 after ANN-1, which on 10K files cost ~5 ms of record-decode
time per query for no recall gain (rerank cost ≈ 10 µs per candidate
on hardware AES; a 10K index with ~98% recall needs only ~100
candidates). The new formula is `(n_vectors / 200).clamp(100, 1000)`:

| Corpus | Old n_rerank (ANN-1) | New n_rerank (ANN-1.1) | Rationale |
|--------|----------------------|------------------------|-----------|
| 10K    | 500                  | **100**                | Grid knee at 10K was n_rerank=100 at 0.964 recall |
| 100K   | 500                  | **500**                | Grid knee at 100K was n_rerank=500 at 0.982 recall |
| 1M     | 500                  | **1000** (cap)         | Linear extrapolation + clamp; measured in `ann_defaults_v0_6_0` where feasible |

`n_probe` auto formula was tightened from ANN-1's `ceil(partitions / 2)`
to `max(ceil(partitions / 2), min(partitions, 100))` after the ANN-1.1
measurements showed the half-probe formula undershoot at 10K (0.914
recall@10 vs the 0.95 target; the ANN-1 grid knee was at full probe).
Full probe for files up to ~10K vectors (100 partitions), half probe
above:
- 10K  ≈ 100 partitions  → 100 (full)
- 100K ≈ 317 partitions  → 159 (half)
- 1M   ≈ 1000 partitions → 500 (half)
Also recomputed per query so growth takes effect automatically.

### Added

- `IvfPqIndex::effective_defaults()` returns the live `(n_probe, n_rerank)`
  pair that `query()` uses when the caller passes `None` — applies the
  legacy sentinel rule above.
- `index::effective_auto_n_probe(partitions)` and
  `effective_auto_n_rerank(n_vectors)` as `pub(crate)` helpers so the
  build + query paths share one source of truth.
- Five tests in `mnemo/src/index.rs::ann_1_1_tests` using a frozen
  `V052IvfPqIndex` shadow struct:
  (1) a v0.5.2-shaped blob decodes under the current schema;
  (2) **the current build's serialized index decodes under the v0.5.2
      shape** — forward-compat guard against any accidental field
      append (R-001.10);
  (3) stored `(8, 64)` triggers auto formulas at query time;
  (4) new builds with `IndexConfig::default()` store **resolved**
      concrete values (never 0 sentinels);
  (5) explicit non-sentinel values persist verbatim.

### Changed — API cleanup

- **CLI `mnemo index` `--n-probe` / `--n-rerank` default to `0` (auto),
  matching `--partitions` / `--subspaces`.** Previously defaulted to
  `8` / `64` — so `mnemo index` built an index baked to the small
  hardcoded dials even on huge files. Users who want to pin can still
  pass explicit values.
- **`Mnemo::rebuild_index`** now passes `IndexConfig::default()` instead
  of resolving the current index's `(n_probe, n_rerank)` and feeding
  them back as explicit values. Rebuild means "re-tune for the current
  corpus size" — freezing values from the pre-rebuild state defeated
  the point. Users who want to pin can call
  `build_index_with(IndexConfig { … })` directly.
- **`Mnemo::compact_file`** likewise re-derives all parameters by
  passing `IndexConfig::default()` to the rebuild step on the compacted
  file.
- **`IvfPqIndex::info` / `Stats::index` / `mnemo info` / Python
  `db.stats()['index']`** report the **effective** `n_probe` / `n_rerank`
  queries actually use (after the legacy sentinel is applied), not the
  raw stored values. So an upgraded v0.5.x file shows the larger auto
  values it searches with — not the 8/64 baked into the file by the
  old build.

### Performance

- **IVF+PQ rerank:** `query()` now partition-selects to top-`n_rerank`
  with `select_nth_unstable_by` **before** sorting, then sorts only
  the kept slice (R-001.8 part 3). Full sort of all N candidates was
  O(N log N); the new path is O(N) for the select plus O(k log k) for
  the sort of k = n_rerank. At the ANN-1.1 defaults on a 1M file the
  per-query candidate pool is ~500K; the old pipeline sorted every one.

### Numbers at the shipped defaults (M1 Pro, release, hardware AES)

Measured in `test/scripts/perf_v0.5.0.json["ann_defaults_v0_6_0"]`.
Two scenarios per tier: **fresh_install** = `IndexConfig::default()`
build (pq_subspaces=96, auto n_probe + n_rerank); **upgrade_path** =
v0.5.x-built index (pq_subspaces=48, stored 8/64 → ANN-1.1 sentinel
substitutes auto formulas at query time; **no rebuild needed**).

| Tier | Scenario       | n_probe | n_rerank | recall@10 | latency   |
|------|----------------|---------|----------|-----------|-----------|
| 10K  | fresh_install  | 100     | 100      | **0.964** | 1.4 ms    |
| 10K  | upgrade_path   | 100     | 100      | 0.764     | 0.9 ms    |
| 100K | fresh_install  | 159     | 500      | **0.982** | 9.4 ms    |
| 100K | upgrade_path   | 159     | 500      | 0.834     | 7.1 ms    |
| 1M   | fresh_install  | 500     | 1000     | **0.970** | 134 ms    |
| 1M   | upgrade_path   | 500     | 1000     | 0.802     | 97 ms     |

**Fresh install clears the 0.95 target at every tier.** Upgrade path
clears 0.75-0.85 depending on tier — a 2x+ improvement over the
pre-ANN-1 ~0.40 baseline without touching the file. Users who want
the fresh-install recall on an existing file run
`mnemo index --rebuild` / `db.rebuild_index()` to get the ANN-1
pq_subspaces=96 build-time fix as well.

### Upgrade note (for the v0.6.0 release notes)

After upgrading to v0.6.0, your existing `.mnemo` files will:

- Use the new query-time `n_probe` / `n_rerank` auto formulas
  immediately — no rebuild needed. The on-disk index already stores
  everything the formulas need (partition count, live vector count).
- Keep the pre-ANN-1 `pq_subspaces` setting (whatever was baked in at
  build time — usually `dims/8` on v0.5.x files). This is a build-time
  parameter, not query-time, so the ANN-1 pq-subspaces fix (`dims/4`,
  which lifts the 100K ceiling past 0.92) only takes effect for new
  indexes OR after `mnemo index --rebuild` (CLI) /
  `db.rebuild_index()` (Rust / Python). The upgrade-note numbers
  under `ann_defaults_v0_6_0` in `perf_v0.5.0.json` show what an old
  48-subspace index gets with the new query-time defaults vs. a fresh
  96-subspace rebuild.

### Changed — PR ANN-1 (approximate index defaults, from 2026-10-31)

The `IndexConfig::default()` auto-formulas now scale with the index and
query shape instead of fixed small numbers. Measured on the Phase 6
synthetic corpus (M1 Pro, release build, hardware AES):

| Corpus | Old defaults (v0.5.x) | New defaults (ANN-1) | Latency |
|--------|-----------------------|---------------------|---------|
| 10K    | recall@10 ≈ 0.40 (n_probe=8, n_rerank=64)  | **recall@10 ≈ 0.98** (n_probe=50, n_rerank=500) | ~2-3 ms/query |
| 100K   | recall@10 ≈ 0.40 (same)                     | **recall@10 ≈ 0.98** (n_probe=159, n_rerank=500) | ~10 ms/query |

Previously `n_probe=8, n_rerank=64` were fixed numbers tuned for a toy
corpus; at 100K that scanned 2.5% of partitions and reranked 64 of
~100,000 candidates. The old defaults' 0.40 recall was mis-filed in
the v0.5.0 CHANGELOG as a "scoring v2 candidate"; the PR ANN-1
diagnose harness (step 1 of the planner's spec) ruled out any engine
bug — full-scan + rerank-1000 hits 0.98 at 10K and 0.92 at 100K, so
the ceiling is tunable, not broken.

Formulas:
- `pq_subspaces` auto: `dims / 4` (was `dims / 8`). On 384-dim data,
  96 subspaces instead of 48. Costs 2× PQ codes per vector (48 → 96
  bytes, negligible against the 1.5 KB raw vector) and ~15 % more
  build time. Required to lift the 100K ceiling past 0.92.
- `n_probe` auto: `ceil(partitions / 2)` (was fixed `8`).
- `n_rerank` auto: fixed `500` (was fixed `64`). Decoupled from `top_k`
  because the index is built before any query knows `top_k`; 500 is
  50× the default `top_k=10` — generous headroom.

Explicit non-zero values on `IndexConfig` still override, so callers
who want the old tiny defaults can set them explicitly (useful for
very small corpora where sqrt(n) partitions is overkill).

**No format change.** The on-disk `IvfPqIndex` schema is unchanged;
the different `pq_subspaces` just serializes differently. Existing
files keep their old defaults until the user calls `rebuild_index` or
`compact_file`. Any explicit `n_probe` / `n_rerank` passed per call
still overrides, as before.

### Added — Python parity

- **`Mnemo.recall(..., n_probe=None, n_rerank=None)`** and
  **`Mnemo.recall_text(..., n_probe=None, n_rerank=None)`** — per-query
  ANN tuning dials now reach the Python surface. `None` means "use the
  index's build-time defaults" (the ANN-1 auto-formulas above). Rust
  and the CLI already had this via `RecallRequest::n_probe/n_rerank`;
  Python users had no handle on it at all. One Python-side test
  (`test_recall_accepts_n_probe_n_rerank_overrides`).

### Docs — PR ANN-1 cleanup

- `mnemo/README.md`:
  - "Approximate index (IVF + PQ)" gains a "Default auto-formulas"
    paragraph pointing at `ann_recall_grid_v2` in `perf_v0.5.0.json`.
  - v0.1.0 Performance-baseline block gets a note that its CLI timings
    were **debug builds**; v0.5.x re-measured on release.
  - v0.5.0 Performance-history row gets two footnotes: (†) the IVF+PQ
    speed in that row was at the old defaults → recall@10 ≈ 0.40, not
    1.0, and the ANN-1 defaults raise it to 0.98; (‡) exact-scan
    timings were on software AES, fixed in v0.5.1.
  - Stale test counts at build-and-test section updated (34→66
    integration, 12→26 CLI smoke).
- `mnemo-python/README.md`:
  - "Install" now leads with `pip install mnemo-engine` (prebuilt
    wheels for every common platform); the maturin steps move under
    a "From source (contributors)" subsection.
  - `recall()` / `recall_text()` kwargs updated for `n_probe` /
    `n_rerank`.
  - `stats()` row notes `fsyncs_last_flush` (shipped unmentioned in
    v0.5.1).
  - New module-level `mnemo.build_info()` row (shipped unmentioned in
    v0.5.1).
- Root `README.md` and `index.html` stay planner-owned — not touched.

### Methodology

Full ANN-1 numbers (diagnose cells + 2×5×5 tuning grid at 10K and
100K) are under new top-level keys `ann_diagnose` and
`ann_recall_grid_v2` in `test/scripts/perf_v0.5.0.json`, next to the
earlier Phase 6 `speed`, `ranking`, `ann_recall_grid`,
`file_size_breakdown`, and `speed_hw_aes` blocks.

### Fixed — PR PY-1 (Python binding: `close()` releases the file lock; GIL released on heavy calls; closed-aware access; re-entrant embedders)

Scoped by REV-001 R-001.11 + the 2026-11-01 SEC-1 reproduction note
("`close()` doesn't release the OS file lock"). Four independent
improvements to the Python binding, no behavior change in the Rust
core beyond the new `Mnemo::embedder_arc()` accessor.

**1. `db.close()` releases the OS file lock synchronously.** Pre-PY-1
`Mnemo.close()` only called `Core::close` (which flushes but holds
the file handle); the exclusive advisory lock sat until Python's GC
collected the object, so `db.close(); reopen(path)` in the same
process raised `Locked`. Only `del db` released the lock. PY-1
wraps the Rust core in `Option<Core>`; `close()` and `__exit__`
`take()` it and drop — the `File` destructor runs synchronously,
which releases the `flock` / `LockFileEx` in the same call. Every
method now routes through a `core()` / `core_mut()` accessor that
raises `RuntimeError: database is closed` after close, so a
post-close call surfaces a clear error instead of a panic or a
stale read. `close()` is idempotent. The matching pattern applies
to `Session` methods, which borrow `Py<Mnemo>` mutably: they now
inherit the closed-handle error automatically.

**2. Heavy calls release the GIL.** `flush`, `recall`, `recall_text`,
`search`, `build_index`, `verify`, `rekey`, `cache_get_semantic`,
`cache_get_semantic_text`, the module-level `open` (Argon2id KDF)
and `compact_file` are now wrapped in `py.allow_threads`. Another
Python thread can tick during a long recall or a Argon2id-paced
reopen; pre-PY-1 any of these pinned the GIL for the whole call.
`compact_file` now also surfaces `cache_before` / `cache_after` in
its returned dict (matching FIX-1 R-001.1's `CompactReport`).

**3. Embedder callbacks are safe to re-enter the database.** R-001.11:
pre-PY-1 the Python binding borrowed `&Core` across `embedder.embed()`,
so a Python embedder that touched `db` from inside the callback
(e.g. `db.dimensions()` for shape probing, or
`db.cache_get(embed_cache_key)`) hit PyO3's "Already borrowed" at
the next method dispatch. PY-1 adds a new
`Mnemo::embedder_arc(&self) -> Option<Arc<dyn Embedder>>` accessor
on the core; `remember_text`, `recall_text`, and
`cache_get_semantic_text` clone the Arc under a short `&Core`
borrow, drop the borrow, then call `embed()` with no `self` borrow
held — so the callback owns the floor.

**4. `rekey(fast=False)` wire-up unchanged** (FIX-1 already fixed the
params inheritance): now runs under `allow_threads` too, so a
production-grade rekey (~50–100 ms Argon2id) doesn't stall the GIL.

**Tests.** `mnemo-python/test_mnemo.py` gains five new cases:
`test_close_releases_lock_and_blocks_further_use` (close then
reopen same path in-process; method on closed handle raises
`RuntimeError: database is closed`; `close()` is idempotent),
`test_with_block_releases_lock_on_exit` (`__exit__` releases the
lock without `del`), `test_session_methods_fail_cleanly_after_db_close`
(session `add_turn` / `recall` / `close` after `db.close()` →
clean error), `test_embedder_callback_can_reenter_db_without_already_borrowed`
(re-entrant `db.dimensions()` from inside the embedder succeeds),
and `test_background_thread_makes_progress_during_long_flush` (a
Python thread ticks during a `verify()` call — the GIL was
genuinely released). The pre-PY-1 `test_persistence_and_reopen`
test loses its `del db` workaround — proof the lock releases on
`close()` alone.

### Fixed — PR FIX-1 (correctness sweep per REV-001 + REV-002)

Reviewer-triaged under REV-001 (R-001.1, R-001.5, R-001.6, R-001.8
parts 1–4) and REV-002 (R-002.2 parts 1–3). Six independent
correctness gaps closed in one PR:

**1. Compaction preserves the result cache (R-001.1 + R-002.2
part 2).** Pre-FIX-1 `Mnemo::compact_file` copied only live memories
and silently dropped the entire result cache — the Planner's interim
`c417d2e` README caveat called that out. Now every live, non-expired
directory entry is copied verbatim into the new file via a new
`copy_cache_entry_from` helper. `accessed_at` and `access_count`
come from the **directory** (the record body only holds the insert-
time snapshot); `created_at`, `ttl_secs`, `cost_hint_ms`,
`key_preview`, `size_bytes`, `content_type`, `value`, `vector` and
`model` come from the body. Tombstoned and TTL-expired entries drop.
`CompactReport` grows two fields (`cache_before`, `cache_after`).
`Mnemo::verify()` now walks the cache too — pre-FIX-1 it checked only
the memory catalog, so a corrupted cache record slipped by.

**2. Read-only `cache_get` / `cache_get_semantic` return the
directory's `accessed_at` (R-002.2 part 1).** Hits by write handles
update only the directory (v5 "no full record rewrite on a hit"
trick); the record body keeps its insert-time snapshot forever. A
read-only handle used to surface that stale body snapshot, so a
read-only reader saw "last accessed = when it was inserted" even
after many hits by concurrent writers. The new code reads from
`self.cache_dir[pos].accessed_at` in the read-only branch instead.

**3. Safe `Mnemo::export_encrypted(dest)` (R-001.5 + R-002.2
part 3).** Added a core method the Python binding now delegates to.
Refuses when `dest` resolves to the open database (Unix: `(dev, ino)`
via `MetadataExt`, catching symlinks and hard links; Windows:
canonicalized paths) — `File::create` would otherwise `O_TRUNC` the
live file to 0 bytes. Streams from the already-open file handle (so
a Windows `LockFileEx` mandatory lock can't block the copy) into a
sibling temp file, `sync_all`s it, renames onto `dest`, fsyncs the
parent directory on Unix. Pre-FIX-1 the Python path was
`close() + fs::copy()` — which left the handle unusable and happily
truncated the database when `dest == path`.

**4. `Mnemo::kdf_params()` + Python `rekey(fast=False)` preserves
the file's KDF (R-001.5).** `kdf_params()` is a new O(1) accessor
returning the file's current Argon2id params. The Python binding's
`rekey(fast=False)` used to pass `KdfParams::default()` — so a file
created with weaker or stronger parameters silently reset on every
rekey, even though the docstring promised inheritance. Now it passes
`self.inner.kdf_params()`.

**5. `EmbedCmd` rejects all-zero and non-finite replies (R-001.6).**
The module doc already promised "any protocol error (… zero vector …)
kills the child" but the check was missing. A buggy embedder
returning `[0, 0, 0, …]` (common on `sentence-transformers` cold
starts) or `[NaN, …]` would silently poison recall:
`Mnemo::remember` refuses all-zero itself, but `cache_get_semantic`
and `recall --text` consumed the result. Both checks now route
through `fail_and_restart` on the same path as a wrong-width reply.
Two new `tests/cli_smoke.rs` cases drive them.

**6. `stats()` / lazy agent set, dimensions over stats, no restore-
point churn on cache flushes, Batched `max_age` on reads (R-001.8).**
- `stats()` used to call `memories()?.into_iter().map(|m| m.agent_id).collect()`
  — O(N) AES-GCM decrypts just to list a usually-tiny set of distinct
  agent IDs. Now kept in a per-handle lazy `agent_set: Option<
  BTreeSet<String>>` built once on first `stats()` call, maintained
  in O(1) on `put`, invalidated on `delete`. (The format doesn't
  carry `agent_id` on the catalog entry in v8; v9 will, and this
  shim goes away.)
- Python `insert_default_manifest` now uses `self.inner.dimensions()`
  — a thin O(1) accessor — instead of `self.inner.stats().dimensions`
  (which triggered the agent-set walk above).
- `Mnemo::flush` no longer pushes a restore-point snapshot on a
  cache-only flush. Snapshots don't capture cache state, and every
  push counts against `max_snapshots` (default 256) + rewrites the
  manifest run — so a cache-heavy workload previously evicted every
  real memory restore point within ~256 cache writes.
- `cache_get` / `cache_get_semantic` on read-write handles now
  evaluate `BatchState::should_auto_flush` once at entry too, so
  the `Batched` policy's `max_age` fires when a workload switches
  from writes to pure reads (pre-FIX-1 it only fired on
  `cache_put`).

**Tests.** `mnemo/tests/fix1_correctness_sweep.rs` carries 10 new
cases spanning all six items; `mnemo/tests/cli_smoke.rs` gains
`embed_cmd_rejects_all_zero_vector_and_respawns` and
`embed_cmd_rejects_non_finite_vector_and_respawns`.

### Fixed — PR DUR-1 (torn-header recovery after WAL relocation; obsolete pre-flush lease write dropped)

Reviewer-triaged under REV-001 (R-001.2 "wal relocation leaves a
torn-header window the recovery scan cannot heal", R-001.7 "the
pre-flush leased-header write is now obsolete under SEC-1") and
further sharpened by REV-002 (R-002.1): the Phase 1.3 recovery heals
*only* on `HeaderChecksum`, and `Header::from_page` returns
`BadMagic` / `UnsupportedVersion` *before* the CRC gate, so the
realistic failure mode (the 294-byte header sits inside the first
512-byte sector; storage either writes that sector atomically or
leaves it zeroed / garbled) skips healing entirely. Alongside this,
`ensure_wal_capacity` and `rekey` wrote page 0 directly — a torn
write there was unrecoverable because the WAL region was either empty
(relocation path) or stale (rekey path).

**1. Every post-`create` page-0 write now goes through the WAL
first.** Both `ensure_wal_capacity` (relocation) and `rekey` build the
new header, WAL-commit a single-frame transaction `(0, new_header)`
with `txn_id = wal_seq + 1` *into the new region*, checkpoint page 0,
then zero the first frame header of the predecessor region. A crash
anywhere in that sequence leaves either the old state intact (if
page 0 wasn't overwritten) or the new state recoverable from the new
region (if it was). The initial `create` is the only unlogged page-0
write that remains.

**2. The torn-header scan now walks the whole file.** `Mnemo::open`
reads page 0, and on *any* `Header::from_page` error (`BadMagic`,
`UnsupportedVersion`, `HeaderChecksum`), scans every 8 KiB-aligned
page ≥ 1 for `MWAL` magic and tries each as a candidate WAL-region
start. A candidate is accepted only if (a) its chained-CRC commit
verifies, (b) it carries a `(0, header_page)` frame, (c) that
header's `wal_start` equals the candidate page and `wal_seq` equals
the transaction's id, (d) the DEK unwraps under the passphrase, and
(e) the AES-GCM seal validates. The highest-`txn_id` winner replays
to page 0; if nothing is valid the *original* error is returned, so
non-mnemo files still report `BadMagic` cleanly. The pre-DUR-1 fixed
`TORN_HEADER_SCAN_PAGES = 64` cap is gone.

**3. Seal failure is always `HeaderTampered`, never auto-healed**
(Planner decision 2026-11-01, Option B; supersedes the R-002.1 part 3
"seal-mismatch WAL fallback" draft). The entire 294-byte header lies
inside one 512-byte sector that storage writes atomically — a surviving
0..238 CRC with a failing 242..294 AES-GCM tag cannot be a torn write;
only post-write tampering produces that shape. Silently loading an
authenticated committed header frame from the WAL in that case would
erase the tamper-evidence the seal exists to give. The scan in point 2
is therefore gated on *parse* failures only; `header_tamper_is_
detected_by_v7_seal` (the pre-DUR-1 security regression test) stays
unchanged.

**4. `prepare_for_flush`'s leased header write is removed.** It
existed to close the Phase 1.1 nonce-reuse window (reopen must see a
`write_counter` past any nonce this flush could produce). SEC-1
superseded that: nonces now carry a per-session random prefix, and
`write_counter` is no longer a nonce input, so the leased write
bought nothing but an extra `write + fsync` on every flush.

**5. `open_read_only` recognizes torn-header parse failures.** It used
to map only `HeaderChecksum` to `NeedsWriteOpen`; a zeroed or garbled
sector 0 came back as `BadMagic` even when the file-wide scan would
have found a recoverable committed header frame. Now any
parse-level failure is routed to `NeedsWriteOpen` when the scan turns
up a valid candidate, otherwise the original parse error is returned
unchanged. A `validate_seal` failure stays `HeaderTampered` (same
Option B rule).

**Tests.** `mnemo/tests/dur1_torn_header.rs` covers the sector-level
shapes the spec enumerates: sector 0 zeroed, sector 0 random garbage,
bytes 0..6 corrupted, bytes 242..294 stale with CRC intact →
`HeaderTampered`, a sealed field altered with the CRC recomputed →
`HeaderTampered`, a WAL-relocated transaction larger than 64 pages
with page 0 zeroed, and failpoint sweeps across relocation and rekey
(both the just-flushed and never-flushed variants).
`prop_failpoint_relocation_or_rekey_yields_pre_or_post` in
`proptest_store.rs` extends property 4 to the two new WAL-logged
paths — the live set after a torn relocation or rekey must equal the
pre- or post-op snapshot, never a third state, and at least one of
the two passphrases must open the file after a torn rekey.

**Durability math.** `Stats::fsyncs_last_flush` drops from 4 → 3 on a
steady-state flush (data pages, WAL commit, checkpoint; the leased-
header fsync is gone). A relocating flush adds one fsync
(invalidate-old-region) relative to the pre-DUR-1 count but gains
crash-safety. The crypto module's stale "nonces come from
`(page_number, write_counter)`" doc paragraph is replaced with the
SEC-1 description.

### Not released yet

Holding on `main` to ship together with **Recall scoring v2** as
**v0.6.0** per the planner's step-7 call (both PRs change which
results come back; one minor-version bump covers both). No early
v0.5.2 patch — the ANN-1 diagnose did not surface a user-visible bug
(the pipeline is correct; the old defaults were just too small for
realistic corpora).

## [0.5.2] — 2026-10-31

### Security — PR SEC-1 (AES-GCM nonce reuse across diverged copies)

**Advisory.** Before v0.5.2, page nonces were constructed deterministically
from `(page_no, write_counter)` under a per-file DEK that never changes
after `create`. If you had two copies of the same `.mnemo` file and
*both* copies received writes — scenarios include two laptops syncing
through Dropbox (where "conflicted copies" diverge independently), a
restored older backup resuming operation alongside the current file,
or any workflow where `cp agent.mnemo backup.mnemo` is followed by
writes to both — the two copies' writers would produce pages carrying
**the same encryption nonce under the same key with different
plaintexts**. That breaks AES-GCM's confidentiality (the XOR of the two
plaintexts is recoverable from the two ciphertexts) and its
tamper-evidence (the GHASH authentication key is recoverable, allowing
page forgery with a valid tag).

**What to do.**

1. Upgrade to v0.5.2 (or any later release that includes SEC-1).
2. If you've ever written to two copies of the same file, or resumed
   operation after restoring an older backup alongside an active file,
   you should **rotate your data-encryption-key**. The simplest path is
   `mnemo.compact_file(path, passphrase)` (Python) or
   `Mnemo::compact_file(path, passphrase)` (Rust) — compaction rewrites
   the file through a fresh `random_dek`, so any prior nonce reuse under
   the old key becomes irrelevant for the rewritten pages.
3. Future writes from v0.5.2 don't repeat nonces across copies even
   when `cp` + diverge happens again, because every writable open draws
   a fresh 64-bit random prefix.

**What SEC-1 does not fix.** Full rollback detection — reverting a
`.mnemo` to a byte-identical older state and continuing to use it — is
still out of scope. The only cure for rollback is a monotonic counter
kept **outside** the file; a counter inside the file can itself be
rolled back. See the Security model section of `mnemo/README.md`.

### Fixed — SEC-1 implementation

- Page nonces now follow NIST SP 800-38D §8.2.1 (fixed field +
  invocation field): a **random 64-bit per-session prefix** (drawn
  fresh on every writable open and regenerated if the counter would
  wrap) followed by a **32-bit per-session counter**. The `page_no`
  component of the pre-SEC-1 nonce is dropped — page position is
  already bound through AAD since v6 (`page_no.to_le_bytes()`), so a
  page swapped to a different slot still fails authentication.
  Cross-copy nonce collisions now require two independent sessions
  to draw the same 64-bit random value (birthday bound ~2^32 sessions
  — astronomically unlikely).
- **No format change.** Each page already stores its own 12-byte
  nonce in bytes `[0..12]` of the on-disk image; decrypt reads the
  stored nonce rather than recomputing one. A v0.5.1 file opens
  cleanly on v0.5.2 and vice versa.
- Audited every `aead_encrypt` call site: data-page writes (`pager::
  seal_page` + `pager::flush`) switched to the new per-session scheme;
  WAL frames reuse the same page images and inherit the fix;
  `format::apply_seal` was already on `random_nonce()`; `crypto::
  wrap_dek` was already on `random_nonce()` (via `store`).

### Added — tests

- `mnemo/tests/sec1_nonce_uniqueness.rs` — three targeted invariants:
  (1) no nonce appears in both copies after a fork-and-write
  sequence; (2) nonces drawn in one session don't share the 8-byte
  prefix with nonces drawn in a later reopen of the same file;
  (3) decrypt round-trip still works (format schema unchanged).
- `mnemo/tests/proptest_store.rs::prop_no_page_nonce_repeats_within_file`
  — random `remember` / `flush` / `reopen` sequences on one file;
  every encrypted page's 12-byte nonce must be distinct.

### Release mechanics

Shipped from a `release/0.5.x` hotfix branch cut from the `v0.5.1`
tag, because `main` carries unreleased PR ANN-1 behavior changes
being held for `v0.6.0`. `ci.yml` push + pull-request triggers
extended to cover `release/**` so the hotfix branch runs the full
matrix + fuzz-smoke before tagging. Merged back to `main` after
release.

## [0.5.1] — 2026-10-29

ARM hardware-AES fix. Pure build-config change — no API, no format,
same CHANGELOG `[0.5.0]` behavior otherwise.

### Fixed (PR 11.0 — hardware AES on ARM)

- **`aes` 0.8.4 and `polyval` 0.6.2 run their ARMv8 hardware paths
  only when built with `--cfg aes_armv8 --cfg polyval_armv8`.** The
  v0.5.0 release (and every earlier aarch64 build) didn't set them,
  so the `aarch64-apple-darwin` CLI binary and the `aarch64-apple-
  darwin` + `aarch64-unknown-linux-gnu` wheels ran the constant-time
  software fallback for every page encryption — ~130 MB/s per the
  Phase 6 bench, roughly 5× slower than the hardware path on an M1.
  x86_64 was unaffected (both crates auto-detect AES-NI and CLMUL at
  runtime).
- **Fix:** `.cargo/config.toml` at the repo root sets the cfgs under
  `[target.'cfg(target_arch = "aarch64")']`; `RUSTFLAGS` in both
  `ci.yml` and `release.yml` carries the same flags (env `RUSTFLAGS`
  fully overrides config `rustflags`, so the workflows have to repeat
  them). `release.yml` also passes `rustflags:` into the
  `PyO3/maturin-action` input so the manylinux + zigbuild aarch64
  containers see them. Declared under `[lints.rust] unexpected_cfgs`
  with explicit `check-cfg` in all three Cargo.tomls so `-D warnings`
  doesn't trip on them.
- **Verification surface:** new `mnemo::build_info() -> BuildInfo`
  reports the AES + PMULL backend. `mnemo info` prints the result at
  the top; Python `mnemo.build_info()` returns the same dict. On an
  M1 ARMv8 build with the cfgs active, the output reads:
  ```
  aes:         armv8 hardware
  polyval:     armv8 PMULL hardware
  ```
- **Users installing from crates.io on ARM:** your builds *don't* see
  this repo's `.cargo/config.toml`. Set the cfgs yourself before
  `cargo install mnemo-engine`:
  ```sh
  RUSTFLAGS="--cfg aes_armv8 --cfg polyval_armv8" cargo install mnemo-engine
  ```
  Or add a matching `[target.'cfg(target_arch = "aarch64")']` block to
  your own `~/.cargo/config.toml`. The `mnemo-engine` crate on PyPI
  (installed via `pip install mnemo-engine`) carries the hardware
  path baked in — the fix lives in the wheel's compile step on the
  release-workflow side.

### Added (Phase 6 instrumentation, Phase 11.1 input)

- **`Stats::fsyncs_last_flush: u32`** reports how many `sync_all`
  calls the most recent successful `flush()` on this handle issued.
  Thread-local counter is incremented at every `sync_all` call site
  (`pager.rs` × 2, `wal.rs` × 1, `store.rs` × 2 — the WAL recovery
  path on open); `flush()` snapshots it before and after, exposes
  the delta. The planner wants this before scheduling the write-
  latency work in Phase 11.1 — cutting fsync count preserves
  durability; batching memory writes would not. Surfaced in
  `mnemo info` as `fsyncs/flush: N`.

### Numbers (M1 Pro, release build, 384-dim clustered corpus)

Re-run of the Phase 6 speed benches with hardware AES active, side-by-
side with the v0.5.0 software-AES baseline. Full set under
`test/scripts/perf_v0.5.0.json` — the v0.5.0 numbers stay under `speed`,
the v0.5.1 rerun lives under `speed_hw_aes`.

| Bench | SW AES (v0.5.0) | HW AES (v0.5.1) | Speedup |
|-------|-----------------|-----------------|---------|
| `recall/exact_scan_10k` | 634.6 ms | **105.2 ms** | **6.0×** |
| `recall/exact_scan_100k` | 6.41 s | **1.05 s** | **6.1×** |
| `cache/cache_put_exact_strict` | 611 µs | 471 µs | 1.30× |
| `cache/cache_put_exact_batched` | 397 µs | 295 µs | 1.35× |
| `cache/cache_put_semantic_strict` | 652 µs | 489 µs | 1.33× |
| `open/open_latency_fast_kdf` | 744 µs | 629 µs | 1.18× |

The planner's PR 11.0 C1 call was exactly right: v0.5.0's 623 ms
exact-scan cost at 10K was software AES, not record decryption as such.
Unaffected (as expected):

- `recall/ivfpq_recall_*` — IVF+PQ decrypts only a few partitions per
  query, so AES throughput wasn't a bottleneck there.
- `open/open_latency_secure_kdf` — Argon2id-bound, doesn't use AES.
- `write/remember_*` — fsync-bound.

The exact-vs-IVF+PQ gap narrows from 1,660× to 282× at 10K and from
10,400× to 1,740× at 100K. IVF+PQ remains the right default; the exact
fallback is now usable at smaller corpora. The 1M tier wasn't re-run
(stale 64 s number in the `speed` block is still software AES; expect
roughly 10-11 s on hardware AES, extrapolating from the 6× ratio).

## [0.5.0] — 2026-10-24

Phase 3 release — **bring-your-own-embedder**. The engine now takes
raw text in addition to raw vectors on `remember`, `recall`, and the
semantic cache tools; an `Embedder` trait wires any model you can
invoke from a child process. The persistent-child `EmbedCmd` adapter
spawns your embedder once per handle and talks a one-JSON-line-per-
request protocol over stdio. CLI gets `remember --text` and
`recall --text`; MCP tools pick up a `text` field; `serve --mcp`
takes `--embed-cmd` + `--embed-name` + `--embed-timeout`. All-zero
vectors are now refused at `remember` time (silent-noise fix; the
breaking signal that carries the minor bump). See the entries
below for the five PRs that got us here (10a, 10a.1, 10a.2, 10b +
10b.1, 10b.2).

### Breaking (behavior)

- **All-zero vectors are now refused by `Mnemo::remember`.** They score
  exactly `0.0` on every cosine query — they can't contribute signal,
  but recency/importance can still pull them into top-k as noise. The
  check lives in `store::put` and surfaces as `MnemoError::Invalid`
  with the message `"all-zero vector refused: …"`. Mirrored to the
  Python binding (same `RuntimeError` text). The internal
  `Memory::scaffold_manifest` helper is updated to emit a single-axis
  unit spike (`[1, 0, 0, …]`) so `mnemo init` and
  `Mnemo.insert_default_manifest` still work. **Pre-1.0 convention:
  the minor bump carries the breaking signal, so this ships as v0.5.0,
  not v0.4.2.**

### Phase 3 — bring-your-own-embedder (part 2: PR 10b)

- **`EmbedCmd`** adapter in `mnemo/src/embed_cmd.rs`. Implements the
  `Embedder` trait by spawning a user-supplied command as a
  **persistent child process** (one child per `Mnemo` handle, reused
  for every subsequent embed call). Protocol: one JSON-encoded string
  per line in, one JSON array of floats per line out, flush after
  each reply. Timeout per request (default 60s via
  `DEFAULT_EMBED_TIMEOUT`). Child is reaped on handle drop. Errors
  surface as `MnemoError::Invalid` with the command and position in
  the batch — never a hang. No shell is invoked: the command string
  is shell-split in Rust (quotes honored, no `~` or `$VAR` expansion).
- **CLI `mnemo remember <file> --text "..." --embed-cmd ...
  --embed-name ..."`** — new subcommand that fills the only path to
  write a single memory from the CLI that previously existed (bulk
  `mnemo import` with precomputed vectors was the only option).
  Mirrors Python `remember_text`'s kwargs (`--type`, `--importance`,
  `--agent`, `--metadata` JSON).
- **CLI `mnemo recall <file> --text "..." --embed-cmd ...
  --embed-name ...`** — `--text` is mutually exclusive with
  `--query` / `--query-file`. Works alongside `--no-track` on a
  read-only handle for concurrent-reader scenarios.
- **MCP `mnemo serve --mcp <file> --embed-cmd ... --embed-name ...`**
  — the server spawns the embedder once at startup. `remember`,
  `recall`, `cache_put_semantic`, and `cache_get_semantic` tools now
  accept a `text` param as an alternative to the explicit vector.
  For the semantic cache tools, `model` defaults to the embedder's
  identity name when `text` is used. Tool descriptions in `tools/list`
  updated to document the new input shape. Passing `text` without
  having started the server with `--embed-cmd` returns a JSON-RPC
  error that spells out the fix.
- Reference embedder in `mnemo/examples/embedder_server.py` —
  `sentence-transformers/all-MiniLM-L6-v2`, 384-dim normalized, 15
  lines excluding docstring.
- Closes the Phase 4 "text path waits on Phase 3" note.

### Fixed (PR 10b.2 — EmbedCmd correctness)

- **Timeouts actually fire.** PR 10b's `read_line_with_timeout` was a
  blocking read with a wall-clock check that only ran *after* the read
  returned — a child that stayed silent (hang, deadlock, dead CPU,
  model-load wedge) would block the parent forever despite
  `--embed-timeout`. **Fix:** a background reader thread owns
  `BufReader<ChildStdout>` and forwards each line over an `mpsc`
  channel; `EmbedCmd::embed` reads via `recv_timeout`, so a silent-
  but-alive child trips the deadline deterministically. Side effect:
  stdout is drained in parallel with stdin writes, so a 2,000-text
  batch no longer deadlocks against the child's own stdout buffer.
- **Protocol errors can't produce mismatched vectors anymore.** PR 10b
  returned an error on malformed JSON / wrong width / zero vector but
  left stale replies in the pipe, so the *next* `embed()` call could
  read a leftover line as its first reply and return the previous
  text's vector for a new input. Silent corruption of recall quality.
  **Fix:** any protocol error (write failure, timeout, EOF, malformed
  JSON, wrong width, zero vector, or any line printed to stdout
  *before* a request) now kills the child, drops the reader thread,
  and marks the adapter for restart. The next `embed()` call spawns
  a fresh child + reader with the same argv/env/timeout before
  writing anything, and logs one stderr line saying it restarted and
  why. Rule, enforced by test: *an error is allowed; a mismatched
  vector never is.*
- **Startup-banner footgun has a clear error.** A Python embedder
  that prints `"[loading model...]"` to stdout before entering its
  read loop used to shift every subsequent reply by one line.
  EmbedCmd now detects any line waiting in the pipe before a request
  and errors with `"stdout is reserved for replies only; log to
  stderr instead"`. Documented in the `EmbedCmd` module docs, the
  `mnemo serve --mcp` section of `mnemo/README.md`, and the
  reference embedder script.
- **CLI `--embed-timeout <secs>` on `remember`, `recall`, and `serve`.**
  Default 60s (unchanged). Mirrors the Rust `EmbedCmd::with_timeout`
  setter — set it longer than your slowest observed cold-start reply
  (sentence-transformers' first `encode()` can be 3–5s on CPU).
- **Windows: moved the CLI dispatch onto a worker thread with 8 MiB
  of stack.** Windows' default main-thread stack is 1 MiB, and the
  CLI's `run()` is a single ~600-line match whose debug-mode frame
  reserves space for every variant's locals at once. The extra
  `embed_timeout` field on three subcommands pushed us over the
  edge on Rust 1.95 / `windows-latest` (stack overflow in every CLI
  test, exit code `0xC00000FD`). Spawning `run` on a named worker
  thread sidesteps the whole class — portable, no linker flags,
  no cfg guards. Overhead is ~1 ms, invisible against the file I/O
  that follows.
- Covered by six new tests in `mnemo/tests/cli_smoke.rs`: hang bounded
  by `--embed-timeout`, MCP hang-and-respawn (server survives, next
  call returns the right vector), junk-line realignment, double-line
  realignment, stdout-banner surfaces as a clear error, and a direct
  2,000-text batch call completing without deadlock. The test fake
  embedder returns text-dependent vectors (`v[axis] = len(s) + 1.0`,
  `axis = sum(bytes(s)) % dims`) so a misalignment is detectable at
  the vector level, not just via `is_ok()`.

### Fixed (PR 10a.2 — Python binding only)

- **`Mnemo.close()` and `Mnemo.__exit__` on read-only handles no
  longer raise `ReadOnly`.** Both now delegate to the Rust core's
  `Mnemo::close()`, which short-circuits on read-only (nothing to
  flush) instead of calling `flush()` directly. A latent bug since
  v0.4.0 that only became obvious once PR 10a promoted read-only
  text recall into a routine use case: `with mnemo.open(..., read_only=True)`
  blocks raised on scope exit, and `db.close()` raised on readers.
- **`Mnemo.export_encrypted(dest)` on a read-only handle no longer
  raises.** Same root cause — switched from `flush()` to the
  mode-aware `close()`. A reader can now take a byte-for-byte
  backup of the file without needing to reopen read-write first.
- Covers both with a new `test_read_only_with_block_and_close_are_noops`
  test (with-block exit, explicit `close()`, `export_encrypted`).

### Phase 3 fixups (PR 10a.1)

- **Manifest identity check now reads the canonical nested form.**
  PR 10a wrote and read three flat keys (`embedder_name`,
  `embedder_dimensions`, `embedder_normalize`) on the scaffold
  manifest. The documented convention — `mnemo/README.md`,
  `test/scripts/seed.json`, every file bootstrapped from it — is a
  nested object: `metadata.embedder = { name, dimensions, normalize }`.
  10a's check looked for the flat keys, never found them, treated
  the file as having no recorded identity, and silently accepted
  whatever embedder was passed. **Fix:** canonical read + write is the
  nested object; flat keys are still accepted on read as a legacy alias
  (unreleased dev builds only). Writes always canonicalize to nested
  and remove any legacy flat keys found alongside.
- **`set_embedder` now works on read-only handles.** PR 10a's early
  `if self.read_only { return Err(ReadOnly) }` meant readers (CLI
  `--read-only` commands, any `Mnemo::open_read_only` caller)
  couldn't register an embedder at all — the whole text path was
  gated behind write access. **Fix:** run the dimension + manifest
  identity checks regardless of mode; skip only the manifest upsert
  on read-only (never write from a reader).
- **`test/scripts/project_memory.py` EMBED_MODEL** = `"sentence-
  transformers/all-MiniLM-L6-v2"` (was `"all-MiniLM-L6-v2"`), so
  the identity recorded on the dogfood manifest and the identity
  the script passes to `set_embedder` match exactly under the now-
  canonical nested read path. Same model, same weights, same
  vectors — only the name string changes.
- **AGENTS.md** picks up the "first vector component must be
  non-zero" note on the integration-test row — the Phase 3 zero-
  vector guard trips `for i in 0..N` loops that stuff `i` into the
  first component; prefer `(i as f32) + 1.0`.

### Phase 3 — bring-your-own-embedder (part 1: PR 10a)

- **`Embedder` trait + `EmbedderIdentity`** in `mnemo/src/embed.rs`
  (`pub use mnemo::{Embedder, EmbedderIdentity}`). Minimal surface:
  `identity() -> EmbedderIdentity` + `embed(&[&str]) -> Result<Vec<Vec<f32>>>`.
  Thread-safe (`Send + Sync`) so a handle can share one `Arc<dyn
  Embedder>` across threads.
- **`Mnemo::set_embedder(embedder)`** registers a text embedder on an
  open handle. Dimension-checks against `Mnemo::dimensions()` and
  **identity-checks against the scaffold manifest** — if the manifest
  already records an embedder (`embedder_name` / `embedder_dimensions`
  / `embedder_normalize` metadata keys), the new one must match
  exactly or the call fails with `MnemoError::Invalid` carrying
  `EmbedderIdentity::MISMATCH_MSG`. On first registration into a
  manifest that has no embedder metadata yet, the three keys are
  upserted so a subsequent reopen catches an embedder swap.
- **`Mnemo::remember_text(content, memory_type)`** and
  **`RecallRequest::from_text(&embedder, query)`** convenience paths.
  Both validate the embedder's returned-vector width and bubble up
  embedder failures as `MnemoError::Invalid`.
- **`Mnemo::embedder() -> Option<&dyn Embedder>`** getter so bindings
  can drive their own text-side wrappers without duplicating the
  identity check.
- **Python binding (`mnemo-python`):**
  - `db.set_embedder(fn, name=..., dimensions=..., normalize=True)` —
    accepts any Python callable `embed(texts: list[str]) ->
    list[list[float]]`. Validated once, held on the handle.
  - `db.remember_text(content, memory_type, *, agent_id=None,
    importance=None, session_id=None, ttl_secs=None, shared=False,
    metadata=None)` — mirrors `remember`'s full kwarg surface so
    migration is a one-word swap.
  - `db.recall_text(query, top_k=10, memory_types=None, agent_id=None,
    track_access=True)` — same shape as `recall` but takes a string.
  - `db.cache_get_semantic_text(namespace, text, threshold=0.97)` —
    text-side semantic cache lookup, uses the embedder's `name` as
    the semantic cache's `model` component so a different embedder's
    entries don't match.
- **`test/scripts/project_memory.py` moved to the text path** —
  `set_embedder(embed_texts, name=EMBED_MODEL, dimensions=DIMENSIONS,
  normalize=True)` at open time, then `remember_text` / `recall_text`
  everywhere. Fixes the zero-vector dogfood footgun that produced
  ULID `01M3ST1KRS5G7P07691SB5TNYF` on v0.4.1.
- **Not in this PR, intentionally:** the heavy `embed-fastembed`
  feature (PR 10c), and the `mnemo remember/recall --embed-cmd ...`
  CLI/MCP text paths (PR 10b). This PR keeps the dep tree unchanged
  so `cargo deny check` stays silent.

## [0.4.1] — 2026-09-25

Patch release. **No format change** — 0.4.1 opens any 0.4.x file, and
files written by 0.4.1 open on 0.4.0. This is the first release
published through PyPI Trusted Publishing (OIDC); no repo-side
`PYPI_API_TOKEN` was used.

Cumulative deltas since v0.4.0, grouped by shipping PR:

### Security / hardening

- **PR 7 — Phase 1.2 fuzz harness.** New `mnemo/fuzz/` standalone
  `cargo-fuzz` crate with five libFuzzer targets covering every
  untrusted-input parser: `fuzz_header` (page-0 header, pre-passphrase
  attack surface, v8 layout), `fuzz_wal_replay` (WAL scan on open),
  `fuzz_record_decode` (MessagePack `Memory` + `CacheEntry` decode),
  `fuzz_cache_directory` (`Vec<CacheDirectoryEntry>` decode incl. the
  `#[serde(default)]`-tolerant PR 4 fields), `fuzz_mcp_frame` (MCP
  stdio JSON-RPC request-line parse). Targets reach into the crate
  via `mnemo::__fuzz::*` (`#[doc(hidden)]` — not part of the stable
  API). CI runs each target for 60s on every PR (`fuzz-smoke` job,
  nightly) and 10 min/target weekly (`fuzz-weekly.yml`, Sundays
  05:00 UTC, uploads crash artifacts on failure). `wal::recover`
  was refactored to delegate to a byte-slice variant
  `recover_bytes(&[u8], u64)` so the WAL scanner fuzzes without
  needing a `File`; behavior is unchanged for production callers.
- **PR 8 — Phase 1.3 proptest state machine + crash injection.**
  New `mnemo/tests/proptest_store.rs` with four properties over the
  operation alphabet (`remember` / `delete` / `flush` / `reopen` /
  `restore_to` / `compact_file` / `cache_put` / `cache_get` /
  `cache_purge`) under both `CacheFlushPolicy::Strict` and
  `Batched { max_dirty, max_age }`: (a) flush + reopen preserves
  the observable memory set; (b) batched-policy `cache_get` never
  surfaces a stale/wrong value across the crash boundary; (c) a
  partial-flush crash (WAL commit not reached) reverts the reopened
  database to the last committed state; (d) arming a fail-after-N-
  writes hook during `flush()` yields either the pre-flush or the
  post-flush state on reopen, never a third state (the atomicity
  invariant). Adds `proptest = "=1.5.0"` as a dev-dep (MSRV 1.75
  safe), a new optional `failpoints` feature exposing
  `mnemo::__failpoints::set_writes_until_fail` (`#[doc(hidden)]`,
  not stable API), and a `pub(crate)` `__failpoint_check()` in
  `pager.rs` that is a zero-cost stub outside `cfg(test)` and the
  `failpoints` feature. Hooks land in `pager::write_raw`,
  `pager::write_sealed`, `pager::flush` (per-page), and
  `wal::commit` — every file-writing site in the durability path.
- **PR 9 — Phase 1.4 supply-chain + fmt-check CI.** Adds
  `mnemo/deny.toml` with three checks wired into a new `deny`
  CI job (prebuilt cargo-deny via `taiki-e/install-action`):
  advisories cross-referenced against the RustSec DB, an
  SPDX license allowlist (Apache-2.0-compatible: Apache-2.0,
  MIT, BSD-2/3, ISC, Zlib, 0BSD, Unicode-DFS-2016, Unicode-3.0,
  CC0-1.0, MPL-2.0, and Apache-2.0 WITH LLVM-exception), and
  a duplicate-major-version check (`multiple-versions = "warn"`
  as a first-landing safety net; follow-up PR flips to `deny`
  once CI has enumerated the necessary skip set). Wires
  `cargo fmt --check` into the rust matrix job so rustfmt
  drift is caught at PR time (previously only clippy gated).
  Switches the release workflow's PyPI publish from the
  deprecated `maturin publish/upload` path (PyO3/maturin#2334)
  to PyPI Trusted Publishing via `pypa/gh-action-pypi-publish`
  — no long-lived `PYPI_API_TOKEN`; each release mints a
  short-lived OIDC token from GitHub and trades it with PyPI.
  Requires a one-time PyPI-side trusted-publisher registration
  (owner: `toarchkumar`, repo: `mnemo`, workflow: `release.yml`,
  environment: `pypi`).
- **PR BP — Python binding parity.** Additive; no format change, no
  breaking API on the existing surface. Fills the gaps identified
  by the 2026-09-20 audit so every user-facing method on
  `Mnemo` in Rust is reachable from Python:
  - `Mnemo.set_cache_flush_policy(policy, max_dirty=None, max_age_secs=None)`
    — switches the cache-flush lane. Under `"batched"` the Python
    binding stops calling `flush()` after every cache mutation and
    lets the engine's auto-flush thresholds fire; matches the
    Phase 10.3 Rust semantics. Default remains `"strict"` so
    existing callers see unchanged behavior.
  - `Mnemo.set_cache_budget(namespace, max_entries, max_bytes)` —
    per-namespace LRU cap; previously Python was stuck with the
    10 000 / 64 MiB defaults.
  - `Mnemo.memories()` — enumerate every live memory as a list of
    dicts (mirror of the Rust `memories()`).
  - `Mnemo.dimensions()` — plain getter for the vector width.
  - `Mnemo.rekey(new_passphrase, fast=False)` — change the
    passphrase; O(1) in db size (DEK is re-wrapped, pages untouched).
    `fast=True` selects the cheap-Argon2 test params.
  - Module-level `mnemo.compact_file(path, passphrase)` — the
    static rewrite that drops tombstones/expired entries. Returns
    `{"before": int, "after": int}`.
  - `test_mnemo.py` extends with six new checks: `memories() +
    dimensions()`, batched auto-flush surviving reopen, batched
    unflushed-put appearing as a miss (the Phase 1.3 invariant
    surfaced through Python), per-namespace LRU eviction under
    `set_cache_budget`, rekey → reopen with the new passphrase
    (old rejected), and `compact_file` round-trip.
  - **Deferred (logged for a future BP.1):** `build_index_with` /
    `rebuild_index` are not exposed yet — they require thin
    wrappers around `IndexConfig` (n_probe, n_rerank, plus the
    subspace/partition params) that no current Python caller has
    asked for. `build_index()` still works as-is.

## [0.4.0] — 2026-08-28

**On-disk format v7 → v8.** Files written by v0.3.x on v4/v5/v6/v7
migrate transparently on first open under v0.4.0 (the existing
cascade migration extends by one step). **Files written by v0.4.0
do NOT open on v0.3.x** — the header seal's AAD now covers the
new cache-directory pointer, so a 0.3.x build reads the file as
tampered rather than trying to interpret unknown bytes. Pre-1.0,
the minor-version bump carries the breaking-change signal, so
this is 0.4.0 rather than 0.3.3.

Cumulative feature deltas since v0.3.2, grouped by shipping PR:

- **PR 1 — Phase 1.1 file locking + read-only opens** (`fs4`,
  `MnemoError::Locked`/`ReadOnly`/`NeedsWriteOpen`,
  `Mnemo::open_read_only`, CLI `recall --no-track`, Python
  `mnemo.open(..., read_only=True)`).
- **PR 2 — Phase 4 MCP server** (`mnemo serve --mcp`, hand-rolled
  JSON-RPC 2.0, 7 initial tools, `MNEMO_PASSPHRASE`-only auth,
  ready-to-paste Claude Desktop config in the README).
- **PR 3 — Phase 10.1 + 10.3 exact-key result cache, format v8**
  (`result_cache.rs`, `Mnemo::cache_put`/`get`/`delete`/`purge`/
  `stats`, `CacheFlushPolicy::Strict`/`Batched`, CLI
  `mnemo cache <op>`, `page_cache_stats` rename).
- **PR 4 — Phase 10.2 semantic cache** (`cache_put_semantic` /
  `cache_get_semantic`, `SemanticCachePutOpts` with mandatory
  `model`, `DEFAULT_SEMANTIC_THRESHOLD = 0.97`, no format bump —
  optional fields ride under `#[serde(default)]`).
- **PR 5 — Phase 10.4 live surfaces** (five new MCP cache tools,
  seven new Python `cache_*` methods, ~90-line `@db.cached(...)`
  decorator recipe with OpenAI/Anthropic/semantic-mode examples
  in `mnemo-python/README.md`).

Two hotfixes on top of PR 1 kept CI green after Windows exposed
that `LockFileEx` returns `ERROR_LOCK_VIOLATION` (raw OS code 33)
as `ErrorKind::Uncategorized`, and that it is mandatory (unlike
Unix `flock`) — so several tamper/WAL tests needed `drop(db)`
before raw file reads.

Sections below capture the full change list unchanged from the
`[Unreleased]` sequence that these PRs appended.

### Fixed

- **Windows lock-conflict detection** — `open_with_lock` previously
  only mapped Unix `WouldBlock` errors to `MnemoError::Locked`.
  Windows `LockFileEx` returns `ERROR_LOCK_VIOLATION` (raw OS code 33)
  or `ERROR_SHARING_VIOLATION` (32), both surfaced by Rust as
  `ErrorKind::Uncategorized`. All Phase 1.1 lock-collision tests were
  panicking on Windows CI with `Io(...)` instead of `Locked(...)` as
  a result. Added a platform-conditional `is_lock_conflict` helper
  that recognizes both.
- **Windows raw-file-I/O in tests** — 7 tamper/WAL tests read
  (`std::fs::read` or the `read_bytes` helper) or wrote raw bytes
  while the Mnemo handle was still alive. On Unix `flock(2)` is
  advisory so plain reads are unaffected; on Windows `LockFileEx`
  is *mandatory* — any other open of a locked byte range fails with
  `ERROR_LOCK_VIOLATION`. Added `drop(db);` right after `close()`
  in `file_is_encrypted_at_rest`, `page_swap_attack_is_detected_by_aad`,
  `wal_crash_recovery_replays_committed_txn`, `wal_heals_torn_header`,
  `wal_discards_uncommitted_garbage`,
  `wal_region_grows_for_large_catalog`, and inside the closure of
  `fresh_file_uses_small_wal_by_default`. Removed the now-unreachable
  `drop(db)` before subsequent reopens in the same tests.
- **Python test `test_persistence_and_reopen` / `test_index_and_snapshots`
  / `test_wrong_passphrase`** — added `del db` after `close()` before
  reopens. Python's `close()` currently flushes but does not release
  the underlying Rust handle (and thus the OS lock); the Python
  binding needs a follow-up refactor to `Option<Core>` so `close()`
  drops the inner and users don't need the `del` incantation. Tracked
  as a follow-up.

### Added

- **OS file locking (Phase 1.1).** `Mnemo::create` and `Mnemo::open` now
  acquire an exclusive advisory lock on the target `.mnemo` file for the
  lifetime of the returned handle. A second concurrent open (from any
  process) returns the new `MnemoError::Locked { path }` instead of
  silently interleaving WAL frames and corrupting the file. Uses `fs4`
  (`flock` on Unix, `LockFileEx` on Windows); MSRV 1.75 preserved.
- **Read-only opens.** New `Mnemo::open_read_only(path, passphrase)`
  takes a shared OS lock. Multiple read-only handles coexist; a
  read-only handle does NOT coexist with a writer holding the exclusive
  lock (advisory locks via `flock`/`LockFileEx` refuse a shared-lock
  request while an exclusive lock is held, on both Unix and Windows).
  All mutating methods return the new `MnemoError::ReadOnly`; `recall`
  with default `track_access(true)` counts as a mutation and is refused
  (call with `track_access(false)` for read-only recall).
- **Read-only opens fail loud on pending on-disk work.** A read-only
  handle cannot replay a committed-but-uncheckpointed WAL transaction
  nor perform a format-version migration — both would require write
  access. Either case returns the new `MnemoError::NeedsWriteOpen`
  with a `reason`, telling the caller to open read-write once first.
  See the README's Durability section.
- **CLI `--no-track` on `recall`.** Opens the file via
  `Mnemo::open_read_only` with `RecallRequest::track_access(false)`, so
  the command can run alongside an agent process holding the exclusive
  write lock.
- **CLI read-only commands** (`info`, `about`, `list`, `get`, `search`,
  `verify`, `snapshots`, `recall --no-track`) now open via the shared
  lock and coexist with a writer.
- **Python `mnemo.open(..., read_only=True)`** mirrors
  `Mnemo::open_read_only`. Combining `read_only=True` with a
  non-existent path raises `ValueError` (read-only cannot create).

### Changed

- `Mnemo::close()` on a read-only handle is a no-op success (no dirty
  state to persist) rather than returning `ReadOnly` from the inner
  `flush()` call.

### Added (Phase 10.4: live surfaces for the result cache)

- **MCP tools** — `mnemo serve --mcp` gains five cache tools:
  `cache_put`, `cache_get`, `cache_stats`, `cache_put_semantic`,
  `cache_get_semantic`. All mutating variants flush before returning.
  Semantic variants take vectors as JSON arrays (BYO-vector, same
  pattern as `remember` / `recall`).
- **Python bindings** — `Mnemo` gets `cache_put` / `cache_get` /
  `cache_delete` / `cache_purge` / `cache_stats` /
  `cache_put_semantic` / `cache_get_semantic` mirrors. `cache_put` and
  `cache_put_semantic` accept `str` or `bytes` for the value; get
  variants return `bytes` in the `value` field of the response dict.
- **`@db.cached(...)` decorator recipe** — ~90-line pure-Python
  helper documented in `mnemo-python/README.md`, with three copy-paste
  recipes: OpenAI GPT-4o call wrapped end-to-end, Anthropic Claude
  swap-in, and semantic-mode variant using OpenAI embeddings. Not
  shipped as an installable module — the plan called for a helper
  users copy into their project, so the README carries it verbatim.
- **Python API table updated** in `mnemo-python/README.md` with the
  new methods and the `cache_stats` → `page_cache_stats` rename.

### Added (Phase 10.2: semantic cache)

- **`Mnemo::cache_put_semantic(ns, key, vector, value, opts)`** — same
  entry model as `cache_put` plus a required embedding vector and a
  required `model` string in [`SemanticCachePutOpts`]. Vector
  dimensionality is validated against the database's configured
  `dimensions` (same signal as `remember`). Vector is stored on the
  directory entry so lookup can score without decrypting record
  bodies.
- **`Mnemo::cache_get_semantic(ns, query_vector, threshold, model)
  -> Option<(CachedValue, similarity)>`** — top-1 cosine scan over
  live vectored entries in the namespace whose `model` matches the
  query; hits iff `sim >= threshold`. Exact-key entries (those
  without a vector) are transparently skipped. Different-model
  entries are invisible to the query, by design — a hit from a
  different embedder's cache is a bug, not a win.
- **`DEFAULT_SEMANTIC_THRESHOLD = 0.97`** — conservative default,
  model-dependent. Override per call.
- **No format bump.** `CacheEntry` and `CacheDirectoryEntry` gain
  `vector: Option<Vec<f32>>` and `model: Option<String>` fields with
  `#[serde(default)]`. Existing v8 cache entries (created between
  PR 3 and PR 4) decode unchanged as `vector = None, model = None`
  — the exact-key state. The extension rides in-place under v8.
- **Five new integration tests** covering hit above threshold, miss
  below, model-mismatch miss, dimension-mismatch rejection, and
  side-by-side coexistence of exact-key + semantic entries in one
  namespace (backwards-compat regression).
- **`memory::cosine`** promoted to `pub(crate)` so
  `cache_get_semantic` reuses the same scoring routine as `recall`
  — one canonical implementation, one behavior.

Deferred to PR 5 (Phase 10.4): MCP cache tools including
`cache_get_semantic`, Python `db.cache_get_semantic` mirror, and the
`@db.cached(embed=...)` decorator recipe.

### Added (Phase 10.1 + 10.3: exact-key result cache, format v8)

- **On-disk format bump v7 → v8.** Header gains three u64 fields
  (`cache_start`, `cache_pages`, `cache_len`) at bytes 270–293, after
  the v7 seal tag. The v7 header seal AAD is extended to cover them
  for v8+ files, so tampering with the cache pointer trips the seal
  just like every other mutable header field. Migration from v7 is
  trivial: pre-v8 bytes at those offsets are zero, which is the legal
  "empty cache directory" state; no data touched, no page rewrites.
  Follows the AGENTS.md format-version policy end to end.
- **`Mnemo::cache_put` / `cache_get` / `cache_delete` / `cache_purge` /
  `cache_stats`.** SHA-256-hashed keys, per-namespace budgets (default
  10,000 entries / 64 MiB), TTL support, catalog-only access-stat
  updates on hit (v5 recall-trick applied to the cache). `cache_get`
  on a read-only handle succeeds silently without bumping stats.
- **`CacheFlushPolicy::Strict` (default) or `Batched { max_dirty,
  max_age }`.** Batched mode auto-flushes when either threshold
  trips; the flush is a full WAL-committed transaction, so unflushed
  cache entries on a crash are misses, never corruption. **Memory
  writes are never batched** — only cache mutations get the relaxed
  lane. Set via `Mnemo::set_cache_flush_policy`.
- **`Mnemo::set_cache_budget(namespace, CacheBudget)`** for per-namespace
  eviction caps.
- **CLI `mnemo cache <get|put|delete|stats|purge> <file> ...`** — five
  subcommands under a nested-subcommand shape. `mnemo info` gains a
  cache summary line.
- **Nine integration tests** covering put/get roundtrip (json/text/
  bytes), TTL expiry, LRU budget eviction, stats counters,
  persistence across reopen, batched-policy auto-flush + crash
  behavior, read-only handle refusing mutations, and the v7→v8
  migration outcome (empty cache directory).

### Changed

- **`Mnemo::cache_stats` renamed to `page_cache_stats`.** Same rename
  in the Python binding. The `cache_stats` name now belongs to the
  result cache (Phase 10.1) — it takes an optional namespace and
  returns a `CacheStats` struct. Callers on the page-cache pair
  should update to `page_cache_stats` (breaking; documented here).
- **`IndexInfo` derives `Serialize`/`Deserialize`.** Was landed as
  part of PR 2's MCP `stats` tool; noting here for completeness.

### Added (Phase 4: MCP server)

- **`mnemo serve --mcp <file.mnemo>`** — Model Context Protocol server
  over stdio, so any MCP-compatible agent can drive a `.mnemo` file
  as a tool. Tools: `about`, `remember`, `recall`, `forget`, `list`,
  `snapshot_list`, `stats`. Every mutation flushes before returning.
  Passphrase via `MNEMO_PASSPHRASE` only (no CLI-flag fallback).
- **Hand-rolled** rather than depending on `rmcp`. The official SDK
  declares `edition = "2024"` on its workspace, requiring Rust 1.85+;
  our MSRV is 1.75 and locked (`rmp` 0.8.14 and `base64ct` 1.6.0
  transitively pin us). Hand-rolling stdio JSON-RPC framing is ~250
  LoC and adds zero deps beyond `serde_json` (already present). Lives
  in `mnemo/src/mcp.rs`; wired into the CLI via the new `Serve`
  subcommand.
- **README's "Serve as an MCP server" block** near the top with a
  ready-to-paste Claude Desktop `mcpServers` config snippet.
- **Smoke tests** in `cli_smoke.rs` that spawn `mnemo serve --mcp`
  as a subprocess and drive `initialize` / `tools/list` /
  `tools/call` over piped stdin/stdout.
- **`remember` and `recall` are embedder-agnostic** — the caller
  supplies vectors on both. Text-only variants that call an embedder
  land with Phase 3.

## [0.3.2] — 2026-06-22

Distribution rename: `mnemo-db` → `mnemo-engine` on both PyPI and
crates.io. No code or on-disk format changes; v0.3.1 files open
unchanged.

### Why the rename

When v0.3.1 attempted its first automated PyPI publish, the upload was
rejected with HTTP 403: `mnemo-db` on PyPI is a different project
([sattyamjjain/mnemo](https://github.com/sattyamjjain/mnemo), an
MCP-native agent-memory layer built on DuckDB + USearch HNSW +
Tantivy). Independent project, same naming logic — they reached for
`-db` for the same reason we did (the bare `mnemo` is held by an
unrelated 2020-era notebook helper) and they shipped first.

We picked `mnemo-engine` over close alternatives (`mnemodb`,
`mnemo-store`) because (a) the README's own tagline already calls
MNemo an "agent-memory engine"; (b) it reads as a structurally
different category from `mnemo-db`, reducing search-confusion with
the other project; (c) the name is free on every registry we ship to
(crates.io, PyPI).

### Changed

- **`mnemo/Cargo.toml`** — package `name` is now `mnemo-engine`;
  `documentation` URL is `https://docs.rs/mnemo-engine`. Library and
  binary names stay `mnemo`, so `use mnemo::...` and the `mnemo` CLI
  are unaffected.
- **`mnemo-python/pyproject.toml`** — PyPI distribution name is
  `mnemo-engine`. Import name stays `mnemo`. Users move from
  `pip install mnemo-db` (which never resolved for this project) to
  `pip install mnemo-engine`.
- **`mnemo-python/Cargo.toml`** and **`mnemo/bindings/node/Cargo.toml`**
  — `mnemo_core` / `mnemo` path-deps now reference
  `package = "mnemo-engine"` to match the core crate's new name.
- **`AGENTS.md`**, **`mnemo-python/README.md`**, **`index.html`**,
  **`test/scripts/seed.json`** — install commands and the
  distribution-name explanation updated to `mnemo-engine`.

### Notes for downstream users

- `cargo add mnemo-db` and `pip install mnemo-db` will no longer
  resolve to this project. Switch to `cargo add mnemo-engine` /
  `pip install mnemo-engine`.
- The failed v0.3.1 git tag and GitHub Release are retained as a
  historical record of the collision; no PyPI/crates.io artifact
  was ever published under v0.3.1.

## [0.3.1] — 2026-06-15

First *attempted* automated publish to PyPI. The `publish-pypi` job
in `release.yml` was reached for the first time after the maintainer
added `ENABLE_PYPI_PUBLISH=true` and `PYPI_API_TOKEN` to the GitHub
repo. The upload failed with HTTP 403: the `mnemo-db` name on PyPI is
owned by a different project (see the v0.3.2 entry above for the full
rationale). No artifact was published. The git tag and GitHub Release
remain as a historical record. The rename happens in v0.3.2.

The originally-intended changelog text was: "After this lands,
`pip install mnemo-db` resolves to a published wheel on PyPI for the
first time. The CLI binaries continue to ship as GitHub Release
attachments." — that did not happen; the CLI binaries did attach to
the GitHub Release, but no wheel reached PyPI.

## [0.3.0] — 2026-06-15

This release is the consolidation of the Phase 3 (CLI / UX) and Phase 4
(release engineering) work that accumulated against `main` after v0.2.0.
No on-disk format change — v0.2.x files open transparently and continue
to use v7.

### Added

- **`release.yml` GitHub Actions workflow** that fires on `v*` tag
  pushes. Builds the `mnemo` CLI binary for x86_64 / aarch64 Linux,
  x86_64 / aarch64 macOS, and x86_64 Windows; builds matching Python
  wheels via `maturin-action`. All artifacts attach to the auto-created
  GitHub Release. PyPI publishing is opt-in via an `ENABLE_PYPI_PUBLISH`
  repo variable + a `PYPI_API_TOKEN` secret, so first releases produce
  just the GitHub-attached assets until the maintainer is ready to
  automate uploads.
- **MSRV check in CI** — `ci.yml` gained a Linux-only Rust 1.75 job that
  builds the crate and runs the integration + CLI smoke tests, catching
  accidental drift past the declared MSRV.
- **`cargo publish` readiness on `mnemo-db`.** `mnemo/Cargo.toml` gained
  `homepage`, `documentation`, `keywords`, and `categories`, completing
  the required metadata for crates.io. `mnemo-python/Cargo.toml` and
  `mnemo/bindings/node/Cargo.toml` are marked `publish = false` —
  they're built by maturin / napi-rs into their own distribution
  artifacts (PyPI wheel, npm package) and aren't meant for crates.io.

### Changed

- CLI exploration (Phase 3.2): `search` and `recall` accept `--query-file
  <path|->` as an alternative to inline `--query`. File contents
  auto-detected as JSON array, comma-separated, or whitespace-separated
  floats. Makes high-dimensional queries usable from the CLI.
- Python binding (Phase 3.4): `db.recall(..., track_access=True)` exposes
  the read-only-recall flag; new `db.set_max_snapshots(max)` mirrors the
  Rust API.
- CLI (Phase 3.1): passphrase resolution adds a TTY prompt fallback
  (`rpassword`). `init` and `rekey` double-prompt and verify a match.
- Storage (Phase 2.3): `MnemoConfig::max_snapshots` (default 256) caps
  the snapshot manifest; pruning happens at flush time.

### Removed

- The in-tree `mnemo/bindings/python` crate. It was a strict subset of
  the published `mnemo-python/` crate (13 methods vs 25+, no unique
  features). The workspace member list drops it; the standalone crate
  is now the single source of truth for the Python bindings.


## [0.2.0] — 2026-06-13

This release tightens the security model, drops file-size and recall-cost
overhead for small and read-heavy workloads, and makes the surface
agent-friendly enough that an AI agent can be productive against a `.mnemo`
file in one command. The on-disk format moves from **v4 to v7** in three
migration steps; every step is automatic on the next `Mnemo::open`. Pre-0.2
files are upgraded in place — no data loss — but snapshots written by older
builds are dropped during migration (point-in-time recovery into the
pre-migration past is sacrificed for migration simplicity; live data is
preserved).

### Security

- **Closed the AES-GCM nonce-reuse window across crashed flushes** (Phase 1.1
  of the improvement plan). `Mnemo::flush` previously fsynced encrypted data
  pages with bumped `write_counter` values *before* committing the WAL,
  leaving a crash window where the on-disk header still recorded the old
  counter. On reopen, the next flush re-used the same `(page_no,
  write_counter)` nonce on different plaintext under the same DEK — a
  keystream-XOR leak and authentication forgery surface. Fixed by leasing
  counter and page slots in a new `prepare_for_flush` prelude that persists a
  clone of the header with bumped values *before* any encrypted page hits the
  disk. One extra header write + fsync per flush; no format change.
- **Bound page numbers as AES-GCM AAD on every page encrypt/decrypt** (v6,
  Phase 1.2A). An attacker with file-write access can no longer transplant a
  valid encrypted page to a different home slot — the GCM tag refuses to
  decrypt at the wrong page_no. The v5→v6 migration re-encrypts every live
  record page in place under the new AAD.
- **AEAD-sealed the mutable header tail under the DEK** (v7, Phase 1.2B).
  Pre-v7 the only integrity check on `catalog_start`, `next_page`,
  `write_counter`, and friends was an unkeyed CRC-32 that an attacker could
  trivially recompute. v7 appends a small AES-GCM seal whose AAD covers
  every mutable field; rewriting any of them invalidates the GCM tag and
  open errors with `MnemoError::HeaderTampered` instead of silently loading
  stale state. The seal does not prevent rollback to a previous *valid*
  sealed state (replaying an old header byte-block); catching that needs
  monotonic counters tracked outside the file.

### Performance

- **`Mnemo::recall` no longer rewrites full records on access-stat updates**
  (Phase 2.1). `accessed_at` and `access_count` moved from the `Memory`
  record body into `CatalogEntry`. Pre-v5, a top-K recall called
  `self.put(m.clone())` per result, rewriting the full record (vector
  included) to fresh pages — a top-10 recall did roughly
  K × ~vector-size of churn per flush. v5 makes recall an in-place catalog
  mutation: one catalog page rewrite per flush regardless of K. The values
  on `Memory` are still populated (from the catalog) for API compatibility.
- **Default initial WAL right-sized from 64 pages (512 KiB) to 8 pages
  (64 KiB).** A freshly-initialised file with scaffold manifest now occupies
  about 96 KiB on disk — down from ~544 KiB on the v0.1.0 default. The WAL
  auto-grows beyond the initial reservation, so this is a hint about
  expected per-transaction size, not a cap. Configurable via the new
  `MnemoConfig::wal_pages_initial`.

### Added

#### Library

- `Mnemo::about()` — returns the database's self-describing onboarding
  memories (those tagged `metadata.area = "onboarding"`), with the
  canonical manifest entry (tagged `metadata.topic = "manifest"`) hoisted
  to the top regardless of importance. Engine-level entry point for any
  agent to learn what a `.mnemo` file is, which embedder it expects, and
  any other conventions the file's author chose to record — all without
  needing external documentation.
- `Memory::scaffold_manifest(dimensions)` — canonical placeholder manifest
  for a fresh database. Inserted automatically by `mnemo init` so every
  new file is self-describing from creation.
- `RecallRequest::track_access(bool)` — opt out of access-stat updates for
  fully read-only recall. Useful for batch scoring, dry-runs, and
  introspection tooling that shouldn't perturb the database.
- `RecallRequest::metric(Metric)` and `RecallRequest::weights(ScoreWeights)`
  builder methods, for symmetry with the existing `.top_k()`/`.types()`/
  `.agent()`/`.n_probe()`/`.n_rerank()` builders.
- `MnemoConfig::wal_pages_initial: u64` — initial WAL region size in 8 KiB
  pages. Defaults to 8; clamps to `MIN_WAL_PAGES` (2).
- `MnemoError::HeaderTampered` variant for v7 header-seal authentication
  failures.

#### CLI

- `mnemo about <path>` — self-describing briefing for a database. Prints a
  stats header, every onboarding memory sorted with the manifest first,
  and a quick-start footer. Supports `--format table|json|jsonl` and
  `--manifest-only`.
- `mnemo list <path>` — browse live memories with `--type`, `--agent`,
  `--limit`, `--offset`, `--sort created|importance|id`, `--vector`, and
  `--format table|json|jsonl`.
- `mnemo get <path> <ulid>` — fetch one memory by ULID. `--verbose`,
  `--vector`, `--format table|json`.
- `mnemo recall <path> --query VEC` — multi-signal ranked retrieval from
  the CLI (was library-only). `--metric`, `--n-probe`, `--n-rerank`,
  type and agent filters.
- `mnemo init` now auto-inserts a scaffold manifest so brand-new databases
  are self-describing from creation. `--no-manifest` opts out for an
  entirely empty file.
- `mnemo about` tags scaffold manifests as `(scaffold — please replace)`
  in table output so an agent immediately knows it's looking at a
  placeholder.

#### Python bindings

- `db.about()` — Python counterpart to `Mnemo::about()`.
- `db.insert_default_manifest()` — Python counterpart to the CLI's scaffold
  manifest insertion.

#### Documentation and conventions

- `AGENTS.md` at the repo root — tool-agnostic orientation for AI coding
  agents working on the codebase (build commands, conventions, codebase
  layout, dogfood workflow). Different audience from `mnemo about <file>`
  which orients agents *using* a `.mnemo` file.
- "For AI agents" sections in the root, `mnemo/`, and `mnemo-python/`
  READMEs covering the two-command quickstart.
- "Agentic-first" section on the landing page (`index.html`) with a sample
  `mnemo about` terminal output.
- "Self-describing databases" section in `mnemo/README.md` documenting the
  `metadata.area = "onboarding"` convention.
- "Sizing tips" section in `mnemo/README.md` covering WAL right-sizing,
  dimensions-as-a-knob, and Matryoshka (MRL) truncation as the three
  composable size levers.
- `test/scripts/project_memory.py perf <file.json>` workflow for ingesting
  structured performance measurements as episodic memories tagged
  `metadata.area = "performance"`. Schema documented in
  `test/scripts/perf_v0.1.0.json`.

#### Tooling

- GitHub Actions CI (`.github/workflows/ci.yml`) — `cargo test` + `cargo
  clippy --all-targets -- -D warnings` on Linux/macOS/Windows for the Rust
  core, plus `maturin build` + Python tests for the bindings on Linux.

### Changed

- **Distribution renamed from `mnemo` to `mnemo-db`** on both PyPI and
  crates.io. The bare `mnemo` name was already taken in both ecosystems
  (PyPI: an unrelated 2020 notebook assistant; crates.io: `aayushadhikari7/
  mnemo`). The *library* and *import* names stay `mnemo` end-to-end:
  `pip install mnemo-db; import mnemo` works, `cargo add mnemo-db; use
  mnemo::...` works, and the CLI binary is still invoked as `mnemo`.
- `pre_v5_snapshot_manifest` is cleared during migration. PITR is preserved
  forward from the post-migration first flush onward.

### Internal

- `Pager` is now format-version aware. `Pager::new` takes a `version`
  argument; `Pager::set_version` enables mid-flight migration switches.
  `page_aad` returns `page_no.to_le_bytes()` for v6+ and empty for v4/v5.
- Two new private structs in `mnemo/src/store.rs`: `FlushPrelude` (carrying
  pre-flush serialized control plane through the lease) and `CatalogEntryV4`
  (frozen v4 catalog shape used only by the migration path).

---

## [0.1.0] — 2026-05-25

Initial public commit. Encrypted single-file storage, AES-256-GCM
page-level encryption with Argon2id key derivation, write-ahead log with
single-fsync commit, snapshot manifest with point-in-time recovery,
bounded LRU page cache, IVF+PQ approximate-nearest-neighbour index, the
four agent memory types (Episodic, Semantic, Procedural, Working),
multi-signal recall, and the `Session` conversation wrapper. Python
bindings via PyO3 (released as `mnemo` on PyPI; renamed in 0.2.0). CLI
binary with `init`, `info`, `import`, `index`, `search`, `verify`,
`rekey`, `compact`, `snapshots`, `restore`, `demo` subcommands.

[Unreleased]: https://github.com/toarchkumar/mnemo/compare/v0.22.0...HEAD
[0.22.0]: https://github.com/toarchkumar/mnemo/compare/v0.21.2...v0.22.0
[0.21.2]: https://github.com/toarchkumar/mnemo/compare/v0.21.1...v0.21.2
[0.21.1]: https://github.com/toarchkumar/mnemo/compare/v0.21.0...v0.21.1
[0.21.0]: https://github.com/toarchkumar/mnemo/compare/v0.20.2...v0.21.0
[0.20.2]: https://github.com/toarchkumar/mnemo/compare/v0.20.1...v0.20.2
[0.20.1]: https://github.com/toarchkumar/mnemo/compare/v0.20.0...v0.20.1
[0.20.0]: https://github.com/toarchkumar/mnemo/compare/v0.19.1...v0.20.0
[0.19.1]: https://github.com/toarchkumar/mnemo/compare/v0.19.0...v0.19.1
[0.19.0]: https://github.com/toarchkumar/mnemo/compare/v0.18.1...v0.19.0
[0.18.1]: https://github.com/toarchkumar/mnemo/compare/v0.18.0...v0.18.1
[0.18.0]: https://github.com/toarchkumar/mnemo/compare/v0.17.2...v0.18.0
[0.17.2]: https://github.com/toarchkumar/mnemo/compare/v0.17.1...v0.17.2
[0.17.1]: https://github.com/toarchkumar/mnemo/compare/v0.17.0...v0.17.1
[0.17.0]: https://github.com/toarchkumar/mnemo/compare/v0.16.1...v0.17.0
[0.16.1]: https://github.com/toarchkumar/mnemo/compare/v0.16.0...v0.16.1
[0.16.0]: https://github.com/toarchkumar/mnemo/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/toarchkumar/mnemo/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/toarchkumar/mnemo/compare/v0.13.2...v0.14.0
[0.13.2]: https://github.com/toarchkumar/mnemo/compare/v0.13.1...v0.13.2
[0.13.1]: https://github.com/toarchkumar/mnemo/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/toarchkumar/mnemo/compare/v0.12.3...v0.13.0
[0.12.3]: https://github.com/toarchkumar/mnemo/compare/v0.12.2...v0.12.3
[0.12.2]: https://github.com/toarchkumar/mnemo/compare/v0.12.1...v0.12.2
[0.12.1]: https://github.com/toarchkumar/mnemo/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/toarchkumar/mnemo/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/toarchkumar/mnemo/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/toarchkumar/mnemo/compare/v0.9.1...v0.10.0
[0.9.1]: https://github.com/toarchkumar/mnemo/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/toarchkumar/mnemo/compare/v0.8.1...v0.9.0
[0.5.2]: https://github.com/toarchkumar/mnemo/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/toarchkumar/mnemo/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/toarchkumar/mnemo/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/toarchkumar/mnemo/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/toarchkumar/mnemo/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/toarchkumar/mnemo/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/toarchkumar/mnemo/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/toarchkumar/mnemo/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/toarchkumar/mnemo/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/toarchkumar/mnemo/releases/tag/v0.1.0
