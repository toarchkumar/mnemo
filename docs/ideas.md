# Ideas we've explored

Ideas that were looked at and aren't on the roadmap, with what we found
and what would bring each one back. The roadmap itself is in the project
brain (`decision.roadmap-order`).

## One brain for many projects, and namespaces (2026-11-21)

**The idea:** one `.mnemo` file holding several projects, like one SQLite
file holding several apps.

**What the review found** (REVIEWER-A, `REV-016`):
- **One file for many projects: no.** Visibility is a filter, not
  encryption, so a file can't keep one project's memories from another's.
  Unrelated projects would also crowd each other's recall, wait on the
  same write lock, and lose the automatic `.git` discovery.
- **The rule (user, 2026-11-21):** one file is one trust boundary. Files
  separate trust, sharing, sync and lifecycle.
- **Reading across brains** shipped in **`v0.25.0`** as **attached brains**
  (`--attach`, `BrainSet`, `mnemo onboard --with-personal`): a session attaches
  other brains — read-only by default, such as `~/.mnemo/personal.mnemo` or a
  local playbook beside the project brain — and one calibrated recall searches
  them all while preserving one file = one trust boundary.
- **Namespaces** (`_mnemo.namespace`, `--namespace`) could organize goals
  or areas inside one owner's brain, for a monorepo or an app.

**Status:** namespaces aren't on the roadmap. They come back if one brain
holds several unrelated goals and recall or the essence gets crowded.

## Hosted brains for an agent harness (2026-11-19)

**The idea:** one encrypted `.mnemo` file per client in cloud storage,
with keys protected by a cloud key service, as the memory behind an agent
harness that gives outside clients standardized consultation: one
read-only playbook file for the method, plus one file per client.

**What the research found** (REVIEWER-A, `REV-011`):
- **MNemo selling hosted brains: no.** Turso, Cloudflare Durable Objects
  and turbopuffer already sell per-customer isolation cheaply, Turso with
  customer-held keys. Running a router, leases, 24/7 operations and a
  SOC 2 audit doesn't pay for a small team.
- **A consultancy built on MNemo: worth a test, not now.** Clients pay
  for the consulting; memory costs under 1% of that. A file per client
  helps in a client's security review: a hard wall between clients, a
  clean handover, provable deletion. Bulk documents belong in a separate
  search store.
- **The test, if it comes back:** one week, no engine changes, on v0.20.0.
  Keys wrapped by a cloud key service outside the engine
  (`open_with_key`), one host per client file, 5 to 10 likely buyers.
  It passes on 2 or 3 paid pilot commitments and a cold open under 0.6 s.
- **Rules for any hosted design:** upload change sets, never the whole
  file on each save; one cloud key wrapping every client's key, not one
  cloud key per client; compute in the same region as the storage.

**Status:** on hold (user, 2026-11-19). The change-set format (roadmap
step 2) is being designed so it would fit object storage.

## Encrypted sync: relay, Pro and Teams (2026-11-18; updated 2026-12-09)

**The idea:** a zero-trust relay that only ever sees ciphertext, so one person's
brain syncs across machines and cloud sandboxes (Pro), and teams share encrypted
brains, intent claims, and decision provenance without giving a server plaintext
access. `docs/design/sync.md` has the cryptographic and protocol design.

**4-phase private-repo commercial roadmap** (REVIEWER-A, `REV-028.2`,
user-aligned 2026-12-09):
- **Pre-P1 Distribution Gate (free open core first):** ship `v0.24.0` Smarter
  Memory (done), `v0.25.0` Attached Brains (done), `v0.26.0` Decision Provenance
  (done: `mnemo why`, `mnemo brief`, 4-state epistemic provenance, edit
  guardrails), and Public Repeatable Benchmarks (done: `docs/benchmarks.md`,
  Track A + Track B `LongMemEval-S`, CI `--smoke`); launch with a 3-choice
  waitlist on
  `emnemo.com` (Personal Auto-Sync vs Encrypted Team Brain + Intent Claims vs
  Encrypted PR/Decision Provenance) to validate demand before cloud ops spend.
- **P1 Personal Pro:** stateless Rust `mnemo-relay` over S3/R2 storing padded
  `MNSYNC1` envelopes + checkpoint compaction + background MCP auto-sync +
  1-step `mnemo sync pair` across laptops, SSH/Codespaces/cloud sandboxes, and
  mobile + Merchant-of-Record billing.
- **P2 Teams Core:** pair OSS 13.2 per-member key slots + 13.4 Ed25519 signed
  authorship with hosted Team sync, instant member revocation/epoch rotation,
  cross-machine file/module intent claims and wake relay across devs and cloud
  workers, and client-side WebCrypto team inspect/watch.
- **P3 Cross-Team Decision & PR Provenance Companion:** GitHub App / CI
  redacted signed PR decision briefs + team-synced `why`/`brief` across both
  engineering repos and non-code department brains (Product, Marketing, Legal,
  Ops via MCP from Claude Desktop / Antigravity / Google Docs / Notion), keeping
  personal raw prompts private.
- **P4 Self-Hosted Enterprise Relay:** commercial/FSL single-binary
  `mnemo-relay` in customer VPC over customer S3/GCS + Okta SSO/SCIM key-slot
  lifecycle + tamper-evident signed audit export.

**Status:** the free single-machine steps (`mnemo merge` in `v0.21.0`,
encrypted folder change-set sync `mnemo sync` in `v0.22.0`) have shipped. All
paid phases (P1–P4, relay, key slots 13.2, signatures 13.4) remain strictly on
hold pending user go, pricing, and the prerequisites in
`docs/design/sync.md` sections 12–13.

## Public benchmarks (2026-11-18; shipped 2026-12-10)

**The idea:** repeatable benchmarks against `CLAUDE.md`, a notes folder and
other memory tools, published with their scripts.

**Status:** shipped (`benchmarks/`, `docs/benchmarks.md`, CI `--smoke` gate,
Track A SWE Memory & Decision Provenance + Track B MIT `LongMemEval-S`, and
`test/scripts/perf_v0.26.0.json`).

## Demo and launch (2026-11-18)

- **Chosen:** a scripted terminal GIF, re-recorded at every release
  (`docs/demo/`).
- **Not chosen:**
  - a voiced 60 to 90 second video, which mostly matters for a launch;
  - a live in-browser demo, which would take weeks (backlog).
- **A launch day** (HN, Reddit, X): not for now (user).
