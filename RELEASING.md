# Releasing MNemo

One tag, `vX.Y.Z`, releases everything (the mobile packages on the rule
below):

- **the engine:** the CLI binaries and the Python wheels on the GitHub
  Release, the `mnemo-engine` crate on crates.io, `mnemo-engine` on
  PyPI, and (when `.github/release-npm` is `true`) `mnemo-engine` + its
  five `@emnemo/mnemo-engine-<target>` native binary packages on npm;
- **the Swift package:** the XCFramework zip on the GitHub Release, and the
  [`toarchkumar/mnemo-swift`](https://github.com/toarchkumar/mnemo-swift)
  mirror, tagged `X.Y.Z`;
- **the Android library:** `io.github.toarchkumar:mnemo-android` on Maven
  Central, and the AAR on the GitHub Release.

`.github/workflows/release.yml` does all of it, in this order (REL-2):

1. **`version check`:** every manifest agrees, with the tag on a tag run.
2. **Every build, in parallel:** the CLI binaries, the wheels, the sdist,
   (with npm on) the five native `.node` addons, packed npm tarballs and
   isolated 5-runner clean-install smoke tests, and (with mobile on) the
   Swift and Android packages.
3. **`approve the release (vX.Y.Z, mobile true|false, npm true|false)`: the one human
   approval** (the `release` environment). It appears only once every
   build is green, so a failed build publishes nothing anywhere. Its name
   shows the version, mobile mode, and npm mode the run read: check all
   three before approving. Approve it there; nothing else asks. A dry run
   skips this job, and GitHub doesn't evaluate a skipped job's name, so a
   dry run shows it raw (`approve the release (v${{ needs.mobile-prepare...`).
4. **The GitHub Release and the engine publishes:** the Release and its
   assets, crates.io, PyPI, (with npm on) npm (five
   `@emnemo/mnemo-engine-<target>` subpackages strictly first, verified
   live on `registry.npmjs.org`, then unscoped root `mnemo-engine` last),
   and (after `attach` puts `mnemo-vX.Y.Z.mcpb` on the Release) the
   official MCP Registry via secretless `github-oidc`
   (`publish-mcp-registry`, kept independent of `engine-published` so a
   transient registry outage never blocks mobile or other engine publishes).
5. **`engine published (gate)`:** the mobile packages publish only after
   every engine publish succeeded (a registry switched off with
   `ENABLE_CRATES_PUBLISH`, `ENABLE_PYPI_PUBLISH`, or `.github/release-npm`
   counts as done). A mobile failure doesn't undo crates.io, PyPI, or npm:
   fix the cause and re-run the failed jobs.
6. **The mobile publishes:** `mnemo-swift` and Maven Central, then the
   published-package check.

**The mobile packages publish on a rule, not on every release** (user
decision, 2026-11-11). The Swift and Android packages are released only
when:

1. the mobile code changed (the bindings, the stores, the Keystore or
   Keychain code);
2. an engine fix matters on phones (security, data loss, corruption); or
3. a minor version is released: every minor version publishes mobile at
   least once, so mobile is never more than one minor version behind.

Otherwise a release publishes only crates.io, PyPI and the CLI binaries.
Every manifest stays on one version number, so the mobile version numbers
skip; each package carries the engine version it was built from.

**The release commit sets the mode** (RB-004.4, from v0.13.2): the file
`.github/release-mobile` says `true` if the rule above says this release
publishes mobile, and `false` if it doesn't. The tag run reads it from the
tagged commit, so the mode is reviewed with the release, and no re-run can
turn it on (a re-run does read the off switch below again, so it can turn
mobile off). `version check` refuses anything but `true` or `false`,
prints the mode and where it came from, and writes what the commit says to
the run summary. With mobile off, a tag skips the
Swift and Android build, publish and verify jobs, and the GitHub Release
says "Mobile packages not published in this release", with the newest
published versions. The version check still runs, and still requires one
version in every manifest. A dry run picks with its own `mobile` input
instead (Actions > Release > Run workflow), so you can rehearse either kind
of release; when the input differs from the file, `version check` warns,
since a tag of that commit will follow the file.

**`ENABLE_MOBILE_PUBLISH` is only an off switch** (Settings > Secrets and
variables > Actions > Variables). Set to `false` (in any case), it turns
mobile off for every tag, whatever the commit says (for example while a
mobile credential is broken). Otherwise leave it `true` or unset: there's
nothing to flip before or after a tag. Any other value (`off`, `0`, a
stray space) fails `version check`, on a dry run too, so nothing builds
until it's fixed.

**The npm packages follow `.github/release-npm`** (from v0.27.0, `REV-033.1`).
It mirrors `.github/release-mobile`: the committed file says `true` or `false`
(default `false` until the one-time 6-package `@emnemo` npm OIDC bootstrap
below is completed, so crates.io, PyPI, and GitHub Releases are never blocked).
`ENABLE_NPM_PUBLISH` is an optional off-switch repo variable (`false` turns npm
off for every tag). On a manual dry run, pass `-f npm=true` (or `auto`/`false`)
to rehearse building all five native `.node` binaries (`darwin-arm64`,
`darwin-x64`, `linux-x64-gnu` on glibc <= 2.35, `linux-arm64-gnu` via zigbuild
targeting glibc <= 2.35, `win32-x64-msvc`), packing all six npm tarballs,
running the isolated 5-runner clean-install smoke test, and rehearsing
platform-first `npm publish --dry-run` without needing npm credentials.

Every job has a 45-minute limit, and every step a limit of 10 to 20
minutes, so a hang fails the step instead of running for hours.

**Build and publish are separate jobs.** The jobs that compile (the CLI,
the wheels, the sdist, the native `.node` addons, the XCFramework, the
Android libraries) have a read-only token and no secrets, and hand their
output to small jobs that attach or publish it:
- `attach engine assets` puts the CLI binaries, wheels and sdist on the
  Release;
- `publish to crates.io`, `publish to PyPI`, `publish to npm`, and
  `publish to MCP Registry (OIDC)` upload (the MCP Registry job uses
  secretless `github-oidc` with `id-token: write` / `contents: read`,
  runs after `attach` so the `.mcpb` URL is live, skips dry runs, and
  respects optional `ENABLE_MCP_REGISTRY_PUBLISH=false`);
- `mobile (Swift publish)` attaches the zip and pushes the mirror;
- `mobile (Swift verify published)` resolves the published `mnemo-swift`
  version from GitHub and builds against it. It's a job of its own, with no
  secrets, so after a slow runner it can be re-run alone without pushing
  again;
- `mobile (Android publish)` signs, uploads to Maven Central and attaches
  the AAR.

The publish jobs run in the environments `crates-io`, `pypi`, `npm`,
`mnemo-swift` and `maven-central`, and each secret is visible only to the
step that uses it. Every publish also waits for `approve the release`.
Every action is pinned to a commit (Dependabot keeps them current).

## Before the tag

1. **Versions and the mobile mode.** Bump every one of these to `X.Y.Z`.
   The workflow refuses a tag that disagrees with them. Set
   `.github/release-mobile` to `true` or `false` by the rule above.
   - the engine and Python manifests and their lockfiles;
   - Node's `mnemo/bindings/node/Cargo.toml` and `mnemo/bindings/node/package.json`
     (`version` and all five `@emnemo/mnemo-engine-*` `optionalDependencies`
     entries; `tests/release_names.rs` and `version check` enforce parity);
   - `mnemo-uniffi`;
   - `VERSION_NAME` in `mnemo/bindings/kotlin/gradle.properties`;
   - the root `server.json` (the MCP registry's): its `version` and the
     bundle URL in `packages` (`.../download/vX.Y.Z/mnemo-vX.Y.Z.mcpb`);
     `tests/release_names.rs` checks both;
   - the plugins' manifests (v0211-3): `version` in
     `integrations/claude-code/.claude-plugin/plugin.json`,
     `gemini-extension.json`, `integrations/codex/plugin.json` and
     `integrations/antigravity/plugin.json`; `tests/plugins.rs` checks them;
   - the samples (`MARKETING_VERSION` in `examples/mobile/ios/project.yml`,
     and the `mnemo-android` version in the Android sample).
2. **The changelog.** Cut `[Unreleased]` into `[X.Y.Z] - <date>`.
3. **Install lines.** The Swift and Kotlin package READMEs
   (`mnemo/bindings/*/README.md`) name the new version. On a release that
   leaves mobile out, they keep the newest published version, since the
   new one won't exist on `mnemo-swift` or Maven Central (the samples build
   the libraries from this repository, so they still take the new version).
4. **The terminal demo.** Re-record `docs/img/demo.gif`, so it shows this
   release's output: run the `demo` workflow (`gh workflow run demo.yml
   --ref <release branch>`; a pull request that changes `docs/demo/` runs
   it too), download its `demo-gif` artifact (`gh run download <run id> -n
   demo-gif -D docs/img`), look at it, and commit it by its path. The tape
   is `docs/demo/demo.tape`; every command in it runs for real against a
   throwaway brain (`docs/demo/setup.sh`).
5. **CI is green** on the release commit.
6. **The dry run.** It publishes nothing and never waits for an approval,
   so run it on the release branch, with `mobile` set as
   `.github/release-mobile` says (the run summary prints what the commit
   says, and `version check` warns if the input differs):

   ```bash
   gh workflow run release.yml --ref <release branch> -f dry_run=true -f mobile=true -f npm=true
   ```

   It checks:
   - **the engine artifacts (REL-2):** builds the five CLI binaries, the
     five wheels and the sdist exactly as a tag does; the attach job
     downloads them with the tag's pattern and lists the 11 files; the
     crates.io job runs `cargo publish --dry-run`; the PyPI job counts 5
     wheels and 1 sdist. Only the upload steps and `action-gh-release`
     are left out;
   - **the npm packages (when `npm=true`):** builds all 5 native `.node`
     addons (strip + LTO, Linux glibc `<= 2.35`, `< 30 MiB`), packs all 5
     `@emnemo/mnemo-engine-<target>` subpackages + root `mnemo-engine`,
     runs an isolated clean-install ESM/CJS + subpath smoke test on all 5
     native runners, and rehearses platform-first `npm publish --dry-run`
     on all 6 tarballs without credentials;
   - **the Swift package:** builds the XCFramework zip and its checksum,
     then runs an SPM consumer on the iOS simulator against the
     `mnemo-swift` tree, using that zip;
   - **the `mnemo-swift` token:** pushes and deletes a `dry-run-X.Y.Z`
     branch (or runs `git push --dry-run` while the repository is empty);
   - **the published-package check:** resolves the newest version
     `mnemo-swift` already has from GitHub and builds it for the
     simulator, the same two steps a tag runs on the new version
     (`scripts/check-published-package.sh`);
   - **the Android library:** runs a signed `publishToMavenLocal` and a
     Gradle consumer from `mavenLocal()`;
   - **Maven Central:** uploads a deployment that the Central Portal
     validates, then drops (`scripts/central-dry-run.sh`). Central
     refuses a version it already has, so a dry run on a version that's
     already published (between releases, to test a workflow change)
     skips this step with a notice.
7. **The coordination files.** `PLAN.md` and `reviewer_notes.md` are
   frozen archives since 2026-11-17 and are never committed again (see
   AGENTS.md). The coordination lives in the project brain, and its
   backup is step 8.
8. **The brain's backup (from v0.18.0).** Export the project brain with
   the release's own `mnemo`, never an older one that's on the PATH (a
   virtualenv's, a session not yet reinstalled): an older build doesn't
   know what `--git` must leave out. Commit it on its own:
   `mnemo export --git -o docs/brain.md` (no path in this repository).
   Check the header's build line (`written by mnemo X.Y.Z`) names this
   release. CI checks it too (`tests/brain_backup.rs`, since v0.18.1): a
   committed backup whose header names no build, or one below 0.18.0,
   fails.
   `--git` writes the keyed facts, the tasks, the findings and the project
   essence in a fixed order, and never the saved turns, private records,
   messages, claims, presence, a thread's essence, or a `SECURITY` finding
   that isn't `verified` yet. Read the diff before committing: the
   repository is public. From Run 2 this replaces step 7.

**`main` changes during a release** (the site, say) are merged back into
the release branch before the next task: a PR with `main` as head and the
release branch as base, merged with a merge commit (`gh pr merge
--merge`), never a squash, so `main` stays an ancestor and the tag's
fast-forward works.

## The tag

```bash
git tag -a vX.Y.Z -m "MNemo X.Y.Z"
```

```bash
git push origin vX.Y.Z
```

## After the tag

The tag's fast-forward of `main` runs `pages.yml`, which publishes the
assembled site (decision.site-publish). Check its run is green and that
`https://emnemo.com/install.sh` matches the tag's
`install.sh` (it installs the latest release, so it names no version).

Check all five registries:

- **crates.io:** `cargo search mnemo-engine` shows `X.Y.Z`.
- **PyPI:** `pip index versions mnemo-engine` lists `X.Y.Z`.
- **npm** (when `.github/release-npm` is `true`): `npm view mnemo-engine version`
  shows `X.Y.Z`, and all five `@emnemo/mnemo-engine-<target>` packages
  resolve `X.Y.Z`.
- **SPM:** `mnemo-swift` has the tag `X.Y.Z`, and the workflow's
  `mobile (Swift verify published)` job succeeded for it.
- **Maven Central:** the version is on
  `https://central.sonatype.com/artifact/io.github.toarchkumar/mnemo-android`.
  The search index can lag the repository by up to an hour;
  `https://repo1.maven.org/maven2/io/github/toarchkumar/mnemo-android/X.Y.Z/`
  shows it first.

**The MCP registry (automated in `release.yml` via secretless `github-oidc`, from v0.29.1 / `REV-039.1`).**
The `publish-mcp-registry` job runs automatically on tag releases right after
`approve-release` and `attach` (so the GitHub Release `mnemo-vX.Y.Z.mcpb` URL
is live before registry verification), with least-privilege permissions
(`id-token: write`, `contents: read`), zero secrets, and SHA-256-pinned
`mcp-publisher` v1.8.7 (`./mcp-publisher login github-oidc` +
`./mcp-publisher publish server.json`). It skips dry runs, is kept independent
of `engine-published` so a transient registry outage can be re-run standalone
without blocking other publishes, and can be switched off via the optional
repository variable `ENABLE_MCP_REGISTRY_PUBLISH=false`.

Check it's listed: `curl -s
"https://registry.modelcontextprotocol.io/v0/servers/io.github.toarchkumar%2Fmnemo/versions/latest"`
shows `X.Y.Z`. A published version can't change: a fix is a new version.

*Manual fallback / backfill* (if you ever need to publish or backfill a tag
from your own terminal — always publish the release's `server.json` with
`fileSha256` filled in, never the root `server.json` without a hash):

```bash
# mcp-publisher from https://github.com/modelcontextprotocol/registry/releases
d=$(mktemp -d) && cd "$d"
gh release download vX.Y.Z -R toarchkumar/mnemo -p server.json -p 'mnemo-vX.Y.Z.mcpb'
jq -r '.packages[0].fileSha256' server.json; shasum -a 256 mnemo-vX.Y.Z.mcpb   # the same
# Both were attested by the release workflow at the tag, like the binaries:
for f in mnemo-vX.Y.Z.mcpb server.json; do
  gh attestation verify "$f" --repo toarchkumar/mnemo \
    --signer-workflow toarchkumar/mnemo/.github/workflows/release.yml \
    --source-ref refs/tags/vX.Y.Z
done
mcp-publisher login github     # as toarchkumar: the name is io.github.toarchkumar/mnemo
mcp-publisher publish server.json
```

**If a mobile job fails after the engine jobs succeeded,** re-run only the
failed jobs:

- **Swift:** the push step (in `mobile (Swift publish)`) refuses a tag
  that `mnemo-swift` already has. If the mirror was tagged but
  `mobile (Swift verify published)` failed (a slow runner, say), re-run
  that job alone: it pushes nothing. If the published package itself is
  broken, the release is out: fix the cause forward, in the next version.
- **Maven Central** rejects a version it already has. If the deployment
  reached `PUBLISHED`, the release is out; if it failed validation, drop
  it in the Portal (Deployments) and re-run.

**Reading a backtrace from a released binary** (since v0.15): the release
CLI binaries and the wheels' library are stripped (`strip = "symbols"` in
the release profiles), so a panic prints its message with addresses
instead of function names. To read one, rebuild the tag without the strip
(`git checkout vX.Y.Z`, then in `mnemo/` `CARGO_PROFILE_RELEASE_STRIP=none
cargo build --release --features keychain,embed-candle`), and run the same
command with `RUST_BACKTRACE=1`.

## One-time npm OIDC Trusted Publishing bootstrap (6 packages)

`mnemo-engine` distributes 1 unscoped root package (`mnemo-engine`, matching
PyPI and crates.io) plus 5 scoped native binary packages
(`@emnemo/mnemo-engine-darwin-arm64`, `@emnemo/mnemo-engine-darwin-x64`,
`@emnemo/mnemo-engine-linux-x64-gnu`, `@emnemo/mnemo-engine-linux-arm64-gnu`,
`@emnemo/mnemo-engine-win32-x64-msvc`). npm Trusted Publishing (OIDC,
`--provenance`, zero stored `NPM_TOKEN`) can only be configured on npmjs.com
**after each of the 6 packages already exists on the registry**. Keep
`.github/release-npm` at `false` until you complete this one-time bootstrap:

1. **Reserve the free public `@emnemo` npm organization.**
   Sign in to `https://www.npmjs.com/`, create the free public organization
   named `emnemo` (scope `@emnemo`), and verify your account has publish
   rights on `@emnemo`.
2. **Do the one-time initial publish of all 6 packages (platform subpackages
   strictly first, root `mnemo-engine` last).**
   Run a release dry run with `-f npm=true` on the release commit, download
   all 6 packed `.tgz` artifacts (`npm-subpkg-*` and `npm-root`) from that
   workflow run, authenticate locally with `npm login` (or a short-lived
   granular publish token), and publish in order:

   ```bash
   # Download the 6 packed tarballs from a green release.yml run (dry_run=true, npm=true)
   d=$(mktemp -d) && gh run download <RUN_ID> -R toarchkumar/mnemo -p 'npm-*' -D "$d"

   # Publish all 5 platform subpackages FIRST
   for t in darwin-arm64 darwin-x64 linux-x64-gnu linux-arm64-gnu win32-x64-msvc; do
     npm publish --access public "$d"/npm-subpkg-"$t"/emnemo-mnemo-engine-"$t"-*.tgz
   done

   # Verify all 5 are live, then publish unscoped root mnemo-engine LAST
   npm publish --access public "$d"/npm-root/mnemo-engine-*.tgz
   ```

3. **Configure GitHub Actions Trusted Publisher on all 6 packages on npmjs.com.**
   For each of the 6 packages (`@emnemo/mnemo-engine-darwin-arm64`,
   `@emnemo/mnemo-engine-darwin-x64`, `@emnemo/mnemo-engine-linux-x64-gnu`,
   `@emnemo/mnemo-engine-linux-arm64-gnu`, `@emnemo/mnemo-engine-win32-x64-msvc`,
   and `mnemo-engine`):
   - Open the package page on `https://www.npmjs.com/` → **Settings** →
     **Trusted Publisher** → **GitHub Actions**.
   - **Organization / user:** `toarchkumar`
   - **Repository:** `mnemo`
   - **Workflow filename:** `release.yml`
   - **Environment name:** `npm` (create the `npm` GitHub environment with
     deployment rules allowing `v*` tags and `release-*` branches, and no
     required reviewer — `approve the release` gates real tags).
   - Save.
4. **Revoke the temporary token and flip `.github/release-npm` to `true`.**
   If you created a granular token in step 2, revoke it on npmjs.com (or
   `npm logout`). Commit `true` in `.github/release-npm` so every subsequent
   tag publishes all 6 packages automatically via OIDC (`Node >= 22.14.0`,
   `npm >= 11.5.1`, `id-token: write`, `--provenance --access public`) with
   zero stored npm secrets.

## Credentials

They're secrets on `toarchkumar/mnemo`: repository secrets, or secrets of
the environment that uses them, which is better (a branch's copy of the
workflow then can't read them). Renew them before they lapse, or a release
fails at its publish step.

| Secret | Environment | What | Renew by |
|---|---|---|---|
| `MAVEN_CENTRAL_USERNAME`, `MAVEN_CENTRAL_PASSWORD` | `maven-central` | the Central Portal user token `mnemo-github-actions` | **2027-11-09**, when it expires: make a new token in the Portal (View Account > Generate User Token) and update both secrets |
| `MAVEN_SIGNING_KEY`, `MAVEN_SIGNING_KEY_PASSWORD` | `maven-central` | the GPG signing key (RSA 4096, fingerprint `CFAFF7A174EBC15ED5475C4619104D9B3DA89A04`) | **before 2028-11-08**, when it expires: extend it (`gpg --edit-key CFAFF7A174EBC15ED5475C4619104D9B3DA89A04`, then `expire`) and re-send it with `gpg --keyserver keyserver.ubuntu.com --send-keys CFAFF7A174EBC15ED5475C4619104D9B3DA89A04`. The key stays the same, so the secrets don't change unless you replace it |
| `MNEMO_SWIFT_DEPLOY_KEY` | `mnemo-swift` | the private half of an SSH deploy key with write access on `toarchkumar/mnemo-swift`. When it's set, the push uses it | doesn't expire; replace it if it leaks |
| `MNEMO_SWIFT_TOKEN` | `mnemo-swift` | a GitHub token with write access to `toarchkumar/mnemo-swift`, used only while `MNEMO_SWIFT_DEPLOY_KEY` isn't set | **2027-11**, or delete it once the deploy key is in |
| `CRATES_IO_TOKEN` | `crates-io` | the crates.io API token, used only while the repository variable `CRATES_TRUSTED_PUBLISHING` isn't `true` | when crates.io says it expires, or delete it once Trusted Publishing is on |

PyPI and npm need no secrets: both use OIDC Trusted Publishing (the `pypi`
and `npm` environments; npm requires `Node >= 22.14.0`, `npm >= 11.5.1`,
and `id-token: write`, publishing with `--provenance --access public`).
crates.io does the same once the trusted publisher is added on crates.io
(repository `toarchkumar/mnemo`, workflow `release.yml`, environment
`crates-io`) and the variable `CRATES_TRUSTED_PUBLISHING` is `true`.

**The environments (REL-2: one approval per release).**
- `release`: the required reviewer (you), and a deployment rule allowing
  only `v*` tags. Only `approve the release` uses it, on a tag, once every
  build is green; every publish waits for it.
- `crates-io`, `pypi`, `npm`, `mnemo-swift` and `maven-central`: the
  secrets (and, for crates.io, PyPI, and npm, the Trusted Publishing
  claim), and deployment rules allowing `v*` tags and the release branches
  the dry run runs from. **No required reviewer:** the `release` approval
  covers them, and dry runs don't pause.
- **The trade-off:** a dry run on a `release-*` branch can use the registry
  secrets without a click. Only your account can push those branches, and
  every real publish still waits for you. An agent never approves a
  deployment.

**The mirror.** A tag ruleset on `toarchkumar/mnemo-swift` that blocks
updating and deleting tags keeps a published version from being moved.
The deploy key still creates new tags.

The Maven Central namespace `io.github.toarchkumar` is verified once and
stays verified.
