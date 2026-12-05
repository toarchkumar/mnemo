# MNemo developer guide

The developer reference that [AGENTS.md](../AGENTS.md) points to. The rules
it cites by number (tmux rule 10) are AGENTS.md's.

## Repository layout

```
mnemo/              Rust core: library + CLI + integration tests
  src/              format / crypto / pager / wal / store / index / memory / session / cache
  src/bin/mnemo.rs  CLI binary (`mnemo` command after install)
  tests/            integration + cli_smoke
  examples/         quickstart, session
mnemo-python/       PyO3 bindings published as `mnemo-engine` on PyPI
test/               Dogfooding helpers (the brain itself is .git/mnemo/project.mnemo)
  scripts/          project_memory.py — recall, remember, perf, bootstrap (scratch only)
  scripts/seed.json Canonical onboarding seed (manifest + 16 orientation memories)
index.html          Landing page
```

## Build & test

Rust core (most common):

```bash
cd mnemo
cargo build --release
cargo test            # integration tests + CLI smoke + doctests + unit tests
cargo run --example quickstart
cargo run --bin mnemo -- demo
```

Python bindings (only when changing the PyO3 layer):

```bash
cd mnemo-python
pip install maturin
maturin develop --release    # installs into the active venv
python test_mnemo.py
```

Minimum supported Rust version: **1.94** (since v0.15; 1.75 before). The
built-in embedder's candle-core calls `core::arch::x86_64::__cpuid_count`
outside `unsafe`, which Rust 1.93 and older reject on x86_64; CI's `msrv`
job builds `embed-candle` there. All dependency versions are pinned exactly
(`=x.y.z`) for reproducibility.

## Conventions

- `#![forbid(unsafe_code)]` on the core crate — never reach for unsafe.
- Public API gets doc comments (`#![warn(missing_docs)]`).
- Errors flow through `MnemoError` (`thiserror`) — return `crate::Result<T>`.
- No emojis in code or commits.
- New CLI commands follow the pattern in `mnemo/src/bin/mnemo.rs`: a
  `Subcommand` variant + a match arm in `run()` + an entry in the README's
  CLI table.
- New library methods go on `Mnemo` in the matching `mnemo/src/store/`
  submodule (see "Add a library method" below); mirror in the
  Python binding (`mnemo-python/src/lib.rs`) if user-facing.

## Dogfood the engine on yourself

This repo's project memory is its **project brain,
`.git/mnemo/project.mnemo`** (since the v0.16 dogfood switch). Git never
tracks it, every worktree shares it, and its generated key is in the
user's keychain, so no session handles a passphrase. Every session runs
`mnemo onboard`'s hooks: they load a brief (the guide's card, the project's
notes and essence, a short recall) when a session starts, and save the
session's transcript into its own thread (tmux rule 10).

Before substantive work, orient yourself from the brain. In a git
repository the commands take no path:

```bash
mnemo about                                    # what this brain holds
mnemo recall --text "<your task in one sentence>" --no-track
```

Or use the MCP tools the session has (`recall`, `essence` with `op:
"render"`), which the guide's card describes.

**The Worker writes facts**, one per write, each with a key, so a new
version supersedes the old one instead of sitting beside it. The Planner
writes only the project essence and keyed `decision.*`, `spec.*` and
`status.*` facts. Since v0.17 the brain's default agent (`mnemo
default-agent`, `cursor-agent`) gives a keyed write its slot, so a write
needn't name the agent:

```bash
mnemo remember --text "<one fact or decision>" --type episodic --key decision.<topic>
# or the helper, which also takes several at once from a JSON Lines file
# (content, type, importance, metadata, key per line):
python test/scripts/project_memory.py remember --from-file facts.jsonl
# the MCP tool: remember with "key"
```

Use `episodic` for dated events and decisions, `procedural` for how-to
steps, and `semantic` for stable facts. The Reviewers only read (`recall`,
`--no-track`).

`test/scripts/project_memory.py` runs the installed `mnemo` CLI (the first
on the PATH that can read the keychain; `$MNEMO_BIN` overrides it). It also
keeps `perf <file.json>`, which ingests a measurement set as episodic
memories (`test/scripts/perf_v0.1.0.json` has the schema), and `bootstrap`,
which builds a **scratch** brain from `test/scripts/seed.json` and refuses
the project brain, since it wipes what it builds.

**Never commit** a `.mnemo` file (the project brain is under `.git`, so git
can't). `test/.env` and `test/project.mnemo` are the old layout, retired at
the switch. **The one exception:** test fixtures under
`mnemo/tests/fixtures/`, which hold synthetic data under throwaway test
secrets only, never real memories. `.gitignore` lets those through, so
nobody needs `git add -f`.

**If cloud sync touches the working tree:** files named like `name 2.ext`
(a sync conflict copy), "Resource deadlock avoided" (EDEADLK), or files
that aren't on disk mean a sync service is managing the repo folder again.
Stop, don't stage or delete anything, and log `BLOCKED` for the user.

## Common task locations

| Task | Where |
|---|---|
| Add a CLI command | `mnemo/src/bin/mnemo.rs` (Subcommand + match arm + README table) |
| Add a library method | An `impl Mnemo` block in the `mnemo/src/store/` submodule for its area: `open.rs` (create/open, accessors, per-handle settings), `crud.rs` (remember/get/delete, embedder, handle caches), `keyed.rs` (keyed upserts, `update`, history), `threads.rs`, `essence.rs`, `continuation.rs` (`thread_start`, `commit_deltas`), `coordination.rs` (13a: messages, tasks, claims and presence, kept out of recall by `is_coordination`), `recall.rs` (about, search, recall), `ann.rs` (IVF+PQ index), `flush.rs` (flush, close, cache settings), `cache_api.rs` (result cache), `snapshots.rs` (PITR, sessions), `maintenance.rs` (export, rekey, verify, stats, compact), `backup.rs` (`backup_to`, `mnemo backup`: a checked copy taken under the handle's lock, the dated names and `keep`; tests in `tests/backup.rs`), `records.rs` (v9 record internals and `put`), `shared.rs` (`SharedMnemo`, 12.4's protocol), `catchup.rs` (a shared handle's incremental catch-up: every part it applies must equal a fresh open, which `tests/catch_up.rs` checks part by part), `hooks.rs` (hidden test hooks). Public types and constants stay in `store/mod.rs`; private helpers are `pub(super)` only when a sibling needs them, never `pub`. Re-export in `lib.rs` if needed |
| Add a Python method | `mnemo-python/src/lib.rs` (impl Mnemo block) + `mnemo-python/README.md` API table |
| Add an integration test | `mnemo/tests/integration.rs` (uses `KdfParams::fast()` for speed). The hidden `__*` hooks and `MNEMO_DEV_*` switches exist only with the `dev-hooks` feature (HOOKS-1), which the crate's dev-dependency on itself turns on for tests, benches and examples; never enable it for a release target. **Vector tip:** `Mnemo::remember` refuses all-zero vectors since PR 10a (Phase 3) — in a loop like `for i in 0..N { … vec!(i as f32, 0., 0., 0.) }`, the first iteration ships `[0, 0, 0, 0]` and panics. Prefer `(i as f32) + 1.0` on the first component, or any other scheme that keeps the vector non-zero on every iteration. |
| Add a CLI smoke test | `mnemo/tests/cli_smoke.rs` (uses `CARGO_BIN_EXE_mnemo` + tempfile) |
| Add a fuzz target | `mnemo/fuzz/fuzz_targets/<name>.rs` + `[[bin]]` in `mnemo/fuzz/Cargo.toml` + expose entry via `mnemo::__fuzz` in `mnemo/src/lib.rs` + matrix rows in `.github/workflows/ci.yml` (`fuzz-smoke`) and `.github/workflows/fuzz-weekly.yml` |
| Add a proptest scenario | `mnemo/tests/proptest_store.rs` (add a new `proptest! { #[test] fn prop_<name>(...) { ... } }` block; use `Mnemo::create` + `KdfParams::fast()` + `tempfile` so cases stay ~ms). Run tests with `cargo test --features failpoints` so `mnemo::__failpoints` is visible across the integration-test crate boundary. For crash-injection variants, arm the pager hook via `mnemo::__failpoints::set_writes_until_fail(n)` then disarm with `-1` before reopen. |
| Add a licence / advisory exception | `mnemo/deny.toml` — `[licenses].exceptions` for a per-crate SPDX override, `[advisories].ignore` (with reason + expiration) for a time-boxed CVE grant, or `[bans].skip` for a duplicate-version pair we can't collapse. Run `cargo deny check` (from `mnemo/`) locally to verify before pushing. |
| Touch the on-disk format | `mnemo/src/format.rs` (bump VERSION constant + handle the migration) |
| Change the manifest scaffold | `mnemo/src/memory.rs` (`Memory::scaffold_manifest`) |
| Add a mutating method | must guard on `self.read_only` → `MnemoError::ReadOnly` (see `remember`, `flush`, `rekey` for the pattern) and be routed via `Mnemo::open` (not `open_read_only`) in the CLI |
| Add a mobile (Swift/Kotlin) API | `mnemo/bindings/uniffi/src/db.rs` (an `#[uniffi::export]` method on `MnemoDb`; records and enums in `types.rs`). Keep the API curated, take metadata as JSON strings and keys as bytes, and never call the app's embedder while holding the handle lock (embed first, then `with`). Run `cargo test -p mnemo-uniffi` and `cargo clippy -p mnemo-uniffi --all-targets -- -D warnings` (the crate isn't a default member) |
| Add to the Swift package | `mnemo/bindings/swift/Sources/Mnemo/` (`MnemoStore.swift`: a method that goes through `withDatabase`, so it opens lazily and survives a background close, with `write: true` on anything that writes so the flush policy applies; keys in `MnemoKeychain.swift`). Regenerate the bindings and XCFramework with `scripts/build-xcframework.sh` after any change to `mnemo-uniffi` (the generated Swift and `build/` are gitignored). Tests: `swift test` (macOS), and, for anything under `#if os(iOS)` (lifecycle, Keychain, file protection), `xcodebuild test` on an iOS simulator through the XcodeGen host app in `TestHost/` (the Keychain needs an app's entitlements; see the package README) |
| Add to the Kotlin package | `mnemo/bindings/kotlin/src/main/kotlin/io/github/toarchkumar/mnemo/` (`MnemoStore.kt`: a `suspend` method through `withDatabase`, so it runs on the dispatcher, opens lazily and reopens after `close`, with `write = true` on anything that writes so the flush policy applies; keys in `MnemoKeystore.kt`). Regenerate the bindings and `.so` files with `scripts/build-native.sh` after any change to `mnemo-uniffi` (everything under `generated/` is gitignored). Kotlin names come from `uniffi.toml`: the engine's `close` is `closeFile()`, and error fields called `message` are `reason`; add a rename there for any new clash. Tests: `gradle testDebugUnitTest` (JVM, every PR), and `gradle connectedDebugAndroidTest` on an emulator for the Keystore, the `ON_STOP` flush and page sizes (the `android-emulator` workflow) |
| Change a sample app | `examples/mobile/ios/` (SwiftUI; `project.yml` for XcodeGen, `Local.xcconfig` for signing, gitignored) or `examples/mobile/android/` (Compose; the library is an included build). The Benchmark's corpus generators port `mnemo/examples/device_budget.rs` and `benches/corpus.rs`; change them together (the Android `CorpusTest` pins the Rust output). The Android release build has no ProGuard rules of its own, so it tests the library's `consumer-rules.pro`. The on-device run sheet is `examples/mobile/README.md` |
| Cut a release | `RELEASING.md` (the checklist, the dry run, the credential renewals) and `.github/workflows/release.yml`. One `v*` tag releases the engine (crates.io, PyPI), the Swift package (the XCFramework zip and the `toarchkumar/mnemo-swift` mirror) and the Android library (Maven Central). A manual run is a dry run that publishes nothing. The MCP registry listing (v0200-d3): the root `server.json` (bumped with the manifests) and `integrations/mcpb/` (the bundle's `manifest.json`, the `mnemo.sh` launcher, `build.sh`); release.yml's `mcp-bundle` job builds them, `mcp-bundle-check` validates copies in its own job, `attest` attests them and `attach` re-checks the bundle's hash, `tests/release_names.rs` checks they agree, and the registry publish is the maintainer's |
| Add an MCP tool | `mnemo/src/mcp.rs` — extend the JSON schema in `tools_list()` and add a `tool_*` handler dispatched from `tools_call()`. Mutating tools must `db.flush()` before returning. Resources and prompts (12.2) are in `mnemo/src/mcp/context.rs`: anything they show from the brain goes after `guide::FRAMING` and through `guide::escape_brain`, each has a byte budget, and reads don't track access; tests in `tests/mcp_context.rs`. A panic inside a request is caught per request (`serve_inner`); a dev-hooks build's `MNEMO_DEV_MCP_PANIC=<method>` makes one to test it |
| Change the inspector (`mnemo inspect`) | `mnemo/src/bin/mnemo/inspect.rs` (the loader, the `GET`-only loopback server, the JSON routes) and `inspect.html` beside it (the page, compiled in with `include_str!`; no build step). It reads the file once and closes it: never keep a handle open between requests, and never add an endpoint that writes. Tests: `mnemo/tests/inspect_cli.rs`; the acceptance fixture `tests/fixtures/inspect/ios_export.mnemo` is written by the uniffi test `write_the_inspect_fixture` (`cargo test -p mnemo-uniffi -- --ignored write_the_inspect_fixture`) |
| Change the install scripts or the site's generated files | The root files `install.sh` (POSIX `sh`), `install.ps1`, `llms.txt`, `llms-full.txt` and `.claude-plugin/marketplace.json` are the Worker's (12.2), and so are `site/` (published at the site's root: `sitemap.xml`, `robots.txt`, and `social-card.png`, drawn by `docs/img/social-card.py`) and the site's assembly. Since site-1, Pages publishes an assembled site from `main` (`.github/workflows/pages.yml`, decision.site-publish), not `main`'s whole tree: `.github/scripts/assemble-site.sh` takes exactly the root `index.html`, `docs/img/`, these files and everything in `site/`, fails on a missing file or a `site/` file that would replace another, and checks that every published address is there. So they go live when a release tag fast-forwards `main`; a new published file goes on the script's list. The scripts' rules: everything in functions, the last line calls `main`; `MNEMO_VERSION` must be `x.y.z`; `MNEMO_INSTALL_BASE` is an absolute local directory only, and skips the attestation; HTTPS only (`curl --proto '=https' --tlsv1.2`, or `wget --https-only`); download into `mktemp -d`, check the SHA-256 against the release's `SHA256SUMS`, check the attestation with `gh attestation verify` when `gh` is signed in, then one move into `~/.local/bin`; the "Next" line names the full path when that isn't on the PATH. Tests: `tests/install_sh.rs` (run against a local base), `tests/release_names.rs` (the binstall template and the asset names), CI's `scripts` job (shellcheck, the PowerShell parser; the assembly script too), `pages.yml`'s own assembly and check on a pull request that touches the site, and `check-artifacts` in `release.yml` (each script installs the dry run's binary on its target). `llms.txt` and `llms-full.txt` come from `mnemo onboard --guide --format llms-txt|llms-full` |
| Change `mnemo onboard` | `mnemo/src/bin/mnemo/onboard.rs`: the plan (each item is a file to write or remove, or a `claude` call), what each client gets per scope (Antigravity, v0.21.2: `plan_antigravity`, workspace plugin `.agents/plugins/mnemo/` with `plugin.json` and `mcp_config.json` (`-C <root>` local, pathless project), `.agents/rules/mnemo.md`, and `agy` CLI allow rules in `~/.gemini/antigravity-cli/settings.json` (`is_our_agy_rule`; never touches `~/.gemini/config/config.json`); `--undo` also cleans any legacy onboard entry in `~/.gemini/config/mcp_config.json` while keeping the file; `--client` takes `onboard::Target`, not the hooks' `Client`), how it recognises its own entries (`is_our_hook`, `is_our_server`: a `mnemo` command with `hook` or `serve`; since v0.20.2 `is_our_rule`, the Claude Code `permissions.allow` rules `allow_rules` writes for `mnemo wait|inbox|ack` and `mcp__mnemo__*`), and the summary. It shares `mcp_install.rs`'s order-keeping JSON merge, masked diff and atomic write, and `project.rs`'s `.git/info/exclude` block. It has two views (ONBOARD-UX, v0.17.1): at a terminal, the boot-log tags after the writes (`[ ADDED ]`, ...), a future-tense plan before a question, then "Done", "Next" and the guide's pointer (`run_person`, `view_lines`, `show_plan`, `show_tags`, `summary_tty`, from each item's `tty` lines and `apply`'s outcomes); with no terminal, v0.16.1's output, which agents read, unchanged. Tests: `tests/onboard_cli.rs`, with a Python stub `claude` and the dev-hooks key store, never the real keychain or client configs; the terminal view through the dev-hooks switch `MNEMO_DEV_ONBOARD_TTY` and a pty. A slow keychain is `MNEMO_DEV_KEYSTORE_DELAY_MS`. The Claude Code plugin is `integrations/claude-code/` (its skill is generated: `mnemo onboard --guide --format plugin-skill`) with the marketplace `.claude-plugin/marketplace.json` |
| Change a plugin (v0211-3) | `integrations/claude-code/` (Claude Code; its marketplace is `.claude-plugin/marketplace.json`), `gemini-extension.json` at the root with `integrations/gemini/` (Gemini CLI installs the whole repository), `integrations/codex/` (its marketplace is `.agents/plugins/marketplace.json`) and `integrations/antigravity/`. Each runs `mnemo` only through its copy of `scripts/mnemo.sh` (edit the Claude Code one, then copy it to the others) and carries no binary; each README says what the plugin runs and what leaves the machine. Only Claude Code's has hooks (`mnemo hook` speaks Claude Code's and Cursor's formats). The skill copies and Gemini's `GEMINI.md` are `mnemo onboard --guide --format plugin-skill`; the icon is `docs/img/plugin-icon.py`. Bump each manifest's `version` with a release. Tests: `tests/plugins.rs` (and `tests/guide.rs` for the Claude Code skill); `claude plugin validate integrations/claude-code --strict` runs the directory's checks |
| Change the hooks or the redaction | `mnemo/src/bin/mnemo/hook.rs` (`mnemo hook`: the events, the budget and its shares, the input checks, each client's output shape; it must always exit 0, never prompt and never download, so it reads its own command line in `hook::parse_args`, before clap, and handles `-C` itself; a save writes `SAVE_BATCH` turns at a time) and `mnemo/src/redact.rs` (the secret shapes, with true and false cases as unit tests; add a false case with every new shape; cut only next to an ASCII byte, and keep the no-panic proptest passing). Tests: `tests/hook_cli.rs`. Saves need an embedder; tests get one through the dev-hooks switch `MNEMO_DEV_HOOK_EMBED_CMD` (and `_NAME`), never in a release build |
| Touch the built-in embedder | `mnemo/src/builtin.rs` (the pinned model, revision and file SHA-256s, the cache directory, the checked download, the candle forward pass) and `mnemo/src/ident.rs` (identifier-aware recall's rule, with its cases as unit tests); the hook is `Embedder::query_keywords`, asked in `store/recall.rs`. All behind `embed-candle` except `ident.rs` and the hook. A new revision means new hashes and sizes in `FILES` and a new reference in `tests/builtin_embedder.rs`. Tests that need the model read it from `MNEMO_TEST_MODEL_DIR` (CI's `builtin embedder (linux)` job); every CLI test sets `MNEMO_CACHE_DIR` and `MNEMO_MODEL_URL`, so nothing touches the network or the real cache. The retrieval check on the brain is `examples/candle_hard.rs` with `test/scripts/model_compare/` |
| Change the guide for agents (GUIDE-1) | `mnemo/guide/guide.md`, the one source, compiled in through `mnemo/src/guide.rs` (the card between `<!-- card -->` marks, at most 1,200 bytes; `markdown()` and `llms_txt()` cut the deliveries). Fences tagged ` ```sh test ` run and ` ```json mcp ` are sent to the server by `tests/guide.rs`; add `model` when a block needs the built-in embedder's model (CI's `builtin embedder (linux)` job runs those). Every `mnemo …` command in it must parse. A command a later step builds goes on the test's `PENDING_UNTIL_STEP` list, which must be empty at READY. After any change, regenerate the root `llms.txt` with `mnemo onboard --guide --format llms-txt > llms.txt` (a test checks it). Keep the wording plain and short, like the README |
| Touch the result cache | `mnemo/src/result_cache.rs` (types + on-disk shapes) and `mnemo/src/store/cache_api.rs` (the `Mnemo` cache API). **Not `cache.rs`** — that's the page cache. Cache-mutating methods must gate on `self.read_only`, dirty `self.dirty_cache`, and call `self.cache_batch.record_dirty()` so the Batched flush policy fires correctly. |
| Change the merge (`mnemo merge`) | `mnemo/src/store/merge.rs`: `Mnemo::merge_files` (the refusals, the read-only opens, the temp file linked into place) around `merge_core`, a pure function of the two inputs and a fixed `now` (the rules are the module's documentation: deletes by id first, one number per record, ancestry through `_mnemo.ver` and `_mnemo.hlc_prev`, each kind's rule, a key's chain from what was written, the flags from the versions that conflicted), and `Mnemo::merge_conflicts`; the types are in `store/mod.rs`. A new rule needs the same result in every order and grouping: `merge(a,b) = merge(b,a)`, merging an output with an input again changes nothing, and three or four copies merge alike in any grouping. Tests: `tests/merge.rs` (each rule, most checked in every grouping), `tests/proptest_merge.rs` (the laws over random ops, with clocks ahead, behind and in one millisecond, an older build's writes through the dev-hooks `__write_as_older_build_for_testing`, and writes on a merged file; run it with `PROPTEST_CASES=2048` before a PR, and commit any seed it saves, with its shrunk inputs added to the `saved_cases_*` tests), `tests/merge_v0_20_2.rs` (fixtures the published v0.20.2 wrote; `generator/` writes them, and `cargo run --locked -- keyed` only the keyed one), `tests/merge_cli.rs` (the command, its report and refusals, `about`'s count), and the inspector's in `tests/inspect_cli.rs`. Speed and memory: `examples/merge_bench.rs` builds two diverged copies of N records (time `mnemo merge` on them with `/usr/bin/time`; `merge_bench time <dir>` times the rules alone), and its output must stay the same before and after a change. The CLI is `Command::Merge` and `print_merge_report` in `mnemo/src/bin/mnemo.rs`; Python is `merge_files` in `mnemo-python/src/lib.rs`. No MCP tool |

## CI

A GitHub Actions workflow at `.github/workflows/ci.yml` runs on every
push to `main` and every PR. Two jobs:

- `rust (ubuntu-latest | macos-latest | windows-latest)` — `cargo test`
  + `cargo clippy --all-targets -- -D warnings` against `mnemo/` on all
  three platforms in parallel.
- `python bindings (linux)` — `maturin build --release` + `pip install`
  the wheel + `python test_mnemo.py` against `mnemo-python/`.

The `rust` jobs also gate on `cargo fmt --check` (since PR 9), so run
`cargo fmt` (from `mnemo/`) before pushing.

The mobile jobs (the phone cross-builds, `msrv-uniffi`, `swift` on the iOS
simulator, `kotlin`) are in `.github/workflows/mobile-ci.yml` (REL-1). On a
PR they run only when it touches `mnemo/bindings/**`, `examples/mobile/**`,
`mnemo/Cargo.toml`, a `Cargo.lock` or `.github/workflows/**`. On a push to
`main` or a release branch they always run, so an engine-only PR that breaks
a mobile build shows up on its merge.

`.github/workflows/device-runs.yml` (SAMPLE-1) runs
`test/scripts/device_runs/validate.py` when `test/scripts/device_runs/**`
changes: every contributed device run must match the
`device_budget_mobile/1` schema in that folder's README.

## Format-version policy

The format constants live in `mnemo/src/format.rs`:

- `DEFAULT_NEW_VERSION` (currently 9) is the format new files are created
  in, and the one `Mnemo::compact_file` writes.
- `VERSION` (8) is the last pre-v9 format. **Since the v8 sunset (v0.13)
  a read-write handle is always v9:** `Mnemo::open` on a v4–v8 file
  fails with `MnemoError::FormatTooOld`, `open_read_only` still reads a v8
  file (not v4–v7), and no new file can be v8. `MIGRATABLE_FROM` (4) is the
  lowest version `compact_file` can convert; older files are rejected with
  `MnemoError::UnsupportedVersion`.
- `MAX_VERSION` (9) is the newest version this build opens.
- **v4–v8 → v9 happens only through compaction** (`mnemo compact`,
  `Mnemo::compact_file`), the one read-write open that accepts an older
  file (`open_secret_with(.., allow_old: true)`). It migrates v4–v7 in
  memory to v8 on the way, then writes the v9 copy.
- **v8 test coverage is reads of committed fixtures**
  (`mnemo/tests/fixtures/v8/`, written by the published v0.12.3 engine
  through `tests/fixtures/v8/generator`; `tests/v8_fixture.rs`). Nothing in
  the tree writes v8 any more.

**Standing MessagePack rule:** `rmp_serde::to_vec` encodes Rust structs as
positional MessagePack arrays (not named maps), and `rmp-serde` (1.3) rejects
an array with more elements than the struct expects (`LengthMismatch`).
`#[serde(default)]` on an appended field only lets *newer* builds read *older*
data; older builds still reject records written by the newer build. So never
add, remove or reorder fields of a persisted struct (`Memory`, `CatalogEntry`,
`IvfPqIndex`, `CacheEntry`, `CacheDirectoryEntry`, `Snapshot`, or any type
nested inside them) under the same `format::VERSION`. Either bump `VERSION`
with a migration, or store optional per-memory data in `Memory.metadata`
under reserved `_mnemo.*` keys, which older builds carry through untouched.

Rules for any change that touches on-disk shape (catalog encoding, page
crypto, header layout):

1. **Bump `VERSION`** and document the change in the doc-comment history
   on `MIGRATABLE_FROM` (one bullet per bump, newest first).
2. **Add the migration path in `Mnemo::open`** so existing files upgrade
   transparently. Cascade — a v4 file may need to walk through v5, v6,
   ... to current.
3. **Preserve live data.** Past snapshots can be dropped (the migration
   policy does this uniformly; PITR into the pre-migration past is
   sacrificed for migration simplicity), but every live memory must
   survive the upgrade.
4. **Add a regression test** that exercises either the new format or the
   migration boundary.
5. **Update CHANGELOG.md** under `[Unreleased]` and note that the
   on-disk format moved.

If the change is breaking enough that auto-migration isn't viable, fail
fast with a clear error and document the manual upgrade path (e.g.
`compact_file` from the previous build, then open with the new one).

## Pull request expectations

- Run `cargo test` before pushing. The sandbox most agents work in cannot
  always run cargo; if you couldn't, say so in the PR description and CI
  will catch breakage at push time.
- Run `cargo clippy --all-targets -- -D warnings` — CI gates on it.
- Update the relevant README when adding a public API or CLI command.
- If a change affects the on-disk format or any agent-facing convention,
  add a memory to `test/scripts/seed.json` explaining the new behaviour
  so future agents pick it up via recall.
- Format-breaking changes must follow the "Format-version policy" above.
