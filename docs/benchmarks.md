# emnemo Public Benchmarks (`v0.31.0`)

Reproducible, zero-API-key benchmarks measuring **emnemo `v0.31.0`** (`mnemo-engine` / CLI `mnemo`) against five fair local baselines (including a 20-line unencrypted **SQLite FTS5 + cosine RRF** hybrid steelman) using identical 384-dim local embeddings (`Snowflake/snowflake-arctic-embed-xs`), plus fresh `v0.31.0` Rust engine scale and cache measurements at 1K / 10K / 100K memories.

Every number below comes directly from committed machine-readable JSON artifacts:
- Track A (SWE Memory & Decision Provenance) + Track C (Longitudinal Fact-Age & Competing-Value): [`benchmarks/results/v0.31.0-apple-m1-pro.json`](../benchmarks/results/v0.31.0-apple-m1-pro.json)
- Track B (Public MIT LongMemEval-S retrieval-only): [`benchmarks/results/v0.31.0-longmemeval-apple-m1-pro.json`](../benchmarks/results/v0.31.0-longmemeval-apple-m1-pro.json)
- Rust engine micro/scale benchmarks (1K / 10K / 100K + cache): [`test/scripts/perf_v0.31.0.json`](../test/scripts/perf_v0.31.0.json)
- Historical `v0.26.0` records preserved unchanged: [`benchmarks/results/v0.26.0-apple-m1-pro.json`](../benchmarks/results/v0.26.0-apple-m1-pro.json), [`benchmarks/results/v0.26.0-longmemeval-apple-m1-pro.json`](../benchmarks/results/v0.26.0-longmemeval-apple-m1-pro.json), [`test/scripts/perf_v0.26.0.json`](../test/scripts/perf_v0.26.0.json)

---

## Where Baselines Win

Before looking at where emnemo wins, here is where simpler or unencrypted alternatives honestly beat emnemo:

- **Tiny, single-session repos (`CLAUDE.md`)**: When a repository has fewer than ~25 notes that fit inside a single 4 KB prompt header, a plain `CLAUDE.md` file needs zero tooling, zero binary installs, and zero query step (186 B/rec plaintext). emnemo pays off once a repo accumulates multi-session decisions, revisions, and cross-editor work where a full dump blows past prompt budgets (72 KB / ~18K tokens at 387 notes).
- **Raw unencrypted exact-ID substring scan (`ripgrep` / `SQLite FTS5`)**: On plain exact-identifier Recall@5 (`RB-024.2`, `MNSYNC1`, `compute_preview_hash`), lexical-only `markdown_ripgrep` and `sqlite_fts5` hit **1.000** vs. emnemo's **0.880** (and take 188–699 B/rec without vectors or encryption), though both collapse on zero-overlap semantic paraphrases (**0.200–0.280** R@5) and leak **31.9–32.5%** superseded stale entries on Track A (**100%** stale-leak on Track C competing-value chains).
- **Unversioned plaintext multi-session retrieval (`SQLite FTS5 + cosine RRF` steelman)**: On public MIT **LongMemEval-S** (plain chat transcripts with no keyed supersession, no encryption, and uncompressed `float32` vectors), a 20-line unencrypted RRF fusion over SQLite FTS5 + cosine edges encrypted `fp16` emnemo by **1.4 percentage points** on Overall Recall@5 (**0.900** vs. **0.886**) and **0.019** on MRR (**0.839** vs. **0.820**). On the same dataset, emnemo beats both single-signal baselines (`0.857` R@5) and outperforms RRF on **abstention score separation** by **+9.7 points AUROC** (**0.692** vs. **0.595**) while keeping every byte AES-256-GCM encrypted.
- **Cold one-shot CLI vs. warm handle**: Cold CLI invocations pay process startup + loading the 91 MB local Candle embedding model (**339 ms** raw key / **357 ms** Argon2id passphrase). Use the long-lived MCP server (`mnemo serve --mcp`) or a warm Rust/Python/Node handle for sub-millisecond (**0.17–2.54 ms**) search.

---

## Hardware, Environment & Reproduction

| Field | Value |
|---|---|
| Machine | Apple M1 Pro, 8 cores, 16 GB RAM (`arm64`), macOS (`Darwin 25.6.0`) |
| Release & Commit | `mnemo 0.31.0` / `mnemo-engine 0.31.0` (release tag `v0.31.0` commit `28444b3`; zero changes to `mnemo/src`) |
| Shared Embedder | `Snowflake/snowflake-arctic-embed-xs` (384-dim, CLS pooling, arctic query prefix, zero API keys) |
| Track A Seed & Size | `seed=20261210` · 346 live records / 387 written (incl. 24 keyed supersession chains, 2–4 versions each) · 100 queries · 300 archived turns |
| Track B Dataset | Public MIT `xiaowu0162/longmemeval-cleaned` (`longmemeval_s_cleaned.json`, SHA-256 `d6f21ea9d60a0d56f34a05b609c79c88a451d2ae03597821ea3d5a9678c3a442`), deterministic stratified 100/500 questions (70 answerable across all 6 categories + all 30 abstention questions) |
| Track C Seed & Size | `seed=20261210` · 256 chronological records across 4 fact-age buckets (`0-3m`, `3-12m`, `1-2y`, `2y+`) · 48 queries (24 single-value + 24 competing-value superseded chains) |
| Load Average | Track A + C `[2.62, 2.88, 2.78]`; Track B `[3.14, 3.05, 2.85]`; `device_budget` start `[5.95, 7.04, 5.72]`; `cache` end `[9.67, 11.16, 8.97]` |

### Reproduce in One Command

```bash
# 1. Offline CI smoke check (<15s, Track A + Track C, zero network, zero model download)
python3 benchmarks/run.py --smoke --mnemo-bin mnemo/target/debug/mnemo

# 2. Full Track A + Track C suite (installed mnemo 0.31.0 + built-in 384-dim embedder)
python3 benchmarks/run.py --full --output benchmarks/results/local-track-a-c.json

# 3. Optional Track B public MIT LongMemEval-S retrieval-only evaluation
python3 benchmarks/run.py --longmemeval --max-questions 100 \
  --output benchmarks/results/local-track-b.json

# 4. Rust engine scale + cache microbenchmarks (1K / 10K / 100K)
cargo run --release --locked --manifest-path mnemo/Cargo.toml \
  --features benches --example device_budget -- --sizes 1000,10000,100000
cargo bench --locked --manifest-path mnemo/Cargo.toml \
  --features benches --bench cache -- --quick
```

---

## Table 1: Track A — SWE Memory & Decision Provenance

All 6 local baselines run on the exact same 387 chronological SWE records (`seed=20261210`) and identical 384-dim `snowflake-arctic-embed-xs` vectors. Every win metric is paired with an anti-gaming guardrail (**Latest-Truth@1** paired with **Stale-Leak Rate**; **`[Unknown]` Abstention** paired with **False-Abstention Rate**).

| Baseline | Encrypted | Sem R@5 | Sem MRR | ID R@1 | ID R@5 | Latest-Truth@1 | Stale-Leak Rate | `[Unknown]` Abs | False-Abs | Avg Injected (8 KB) | Disk (B/rec) |
|---|:---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `claude_md` (8 KB tail) | No | 0.000 | 0.000 | 0.200 | 0.200 | 0.000 | 0.000* | 0.000 | 0.000 | 8,082 B (~2,021 tok)† | 186.4 |
| `markdown_ripgrep` | No | 0.200 | 0.180 | 0.800 | **1.000** | 0.792 | 0.325 | **1.000** | **0.000** | 1,004 B (~251 tok) | 188.4 |
| `sqlite_fts5` | No | 0.280 | 0.200 | **0.840** | **1.000** | 0.292 | 0.319 | **1.000** | **0.000** | 594 B (~148 tok) | 698.5 |
| `sqlite_cosine` | No | 0.400 | 0.238 | **0.840** | 0.880 | 0.542 | 0.300 | 0.000 | 0.000 | 650 B (~162 tok) | 2,106.2 |
| `sqlite_fts5_cosine_rrf` (steelman) | No | 0.400 | **0.340** | 0.800 | 0.920 | 0.333 | 0.333 | 0.000 | 0.000 | 631 B (~158 tok) | 2,550.7 |
| **`emnemo` v0.31.0 (`mnemo`)** | **AES-256-GCM** | **0.480** | 0.318 | **0.840** | 0.880 | **0.958** | **0.000** | **1.000** | **0.000** | **716 B (~179 tok)** | **1,756.9** |

*\*`claude_md` at an 8 KB tail window fits only 45 of 387 records (0% of older chains remain in-window); full dump is **72,135 B (~18,034 tokens)** — emnemo budgeted recall injects **99.0% fewer tokens** than full `CLAUDE.md` and **91.1% fewer** than an 8 KB window.*
*†Encrypted `emnemo` (`1,756.9 B/rec`, including AES-256-GCM pages, fp16 vectors, BM25 index, and snapshots) is **31.1% smaller on disk** than unencrypted `sqlite_fts5_cosine_rrf` (`2,550.7 B/rec`) and **16.6% smaller** than unencrypted `sqlite_cosine` (`2,106.2 B/rec`).*

**Marker-turn folding (`mnemo compact`)**: Across 300 incrementally ingested session turns (240 marker-only tool/thinking turns + 60 substantive turns), `mnemo compact` folded **240 marker turns** for an **80.0% record reduction** (`300 -> 60` records). Because v0.24+ already omits vectors on marker-only turns at ingest time and 60 compressed turns sit near the v9 snapshot allocation granularity, raw file size changed from `458,752 B` to `475,136 B` (`-3.57%`) on this small 300-turn corpus; on legacy brains with embedded marker vectors, folding reclaims ~768 B/turn directly.

---

## Table 2: Track B — Public MIT LongMemEval-S (Retrieval-Only, Zero API Keys)

Evaluated on a deterministic stratified sample of **100 / 500** questions from `xiaowu0162/longmemeval-cleaned` (`seed=20261210`, covering **all 30 abstention `_abs` questions** and **70 answerable questions** balanced across every official category). All four systems share the exact same 384-dim `snowflake-arctic-embed-xs` session embeddings.

| System | Overall R@5 | Overall MRR | Single-Session R@5 | Multi-Session R@5 | Temporal R@5 | Knowledge-Update R@5 | Abstention AUROC |
|---|---:|---:|---:|---:|---:|---:|---:|
| `sqlite_fts5` | 0.857 | 0.793 | 0.800 | 0.833 | **1.000** | **0.917** | 0.655 |
| `sqlite_cosine` | 0.857 | 0.773 | 0.829 | **0.917** | 0.818 | **0.917** | **0.701** |
| `sqlite_fts5_cosine_rrf` (steelman) | **0.900** | **0.839** | **0.886** | 0.833 | **1.000** | **0.917** | 0.595 |
| **`emnemo` v0.31.0 (AES-256-GCM + fp16)** | 0.886 | 0.820 | 0.857 | 0.833 | **1.000** | **0.917** | 0.692 |

*Key takeaway*: Plaintext unencrypted `sqlite_fts5_cosine_rrf` holds a modest +1.4pp R@5 lead on unversioned chat transcripts, while rank-only RRF discards cosine magnitude and drops **9.7 points AUROC** on abstention separation (`0.595` vs. emnemo's `0.692`).

---

## Table 3: Track C — Longitudinal Fact-Age & Competing-Value Retrieval Delivery

Evaluates all 6 local baselines on the same 256-record chronological corpus (`seed=20261210`, 384-dim `snowflake-arctic-embed-xs`, 4.86 s end-to-end) across **4 fact-age buckets** (`0-3m`, `3-12m`, `1-2y`, `2y+`) split into 24 single-value stable facts and 24 competing-value superseded 3-revision chains.

> **Scope note:** Track C is a zero-API-key **retrieval delivery & stale-leak** evaluation — NOT an LLM reader QA benchmark. It measures whether the latest authoritative truth lands at Rank 1 / Top-5 and whether superseded competing values still leak into the retrieved top-5 context window.

| Baseline | Single R@1 | Single R@5 | Competing Latest-Truth@1 | Competing R@5 | Competing Stale-Leak | `0-3m` Latest@1 / Leak | `3-12m` Latest@1 / Leak | `1-2y` Latest@1 / Leak | `2y+` Latest@1 / Leak |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `claude_md` (8 KB tail) | 0.375 | 0.375 | 0.208 | 0.250 | 0.250* | 0.833 / 1.000 | 0.000 / 0.000* | 0.000 / 0.000* | 0.000 / 0.000* |
| `markdown_ripgrep` | **1.000** | **1.000** | 0.833 | **1.000** | 1.000 | 0.833 / 1.000 | 0.833 / 1.000 | 0.833 / 1.000 | 0.833 / 1.000 |
| `sqlite_fts5` | **1.000** | **1.000** | 0.667 | **1.000** | 1.000 | 0.667 / 1.000 | 0.667 / 1.000 | 0.667 / 1.000 | 0.667 / 1.000 |
| `sqlite_cosine` | **1.000** | **1.000** | 0.500 | 0.875 | 1.000 | 0.500 / 1.000 | 0.500 / 1.000 | 0.500 / 1.000 | 0.500 / 1.000 |
| `sqlite_fts5_cosine_rrf` (steelman) | **1.000** | **1.000** | 0.583 | **1.000** | 1.000 | 0.667 / 1.000 | 0.500 / 1.000 | 0.500 / 1.000 | 0.667 / 1.000 |
| **`emnemo` v0.31.0 (`mnemo`)** | **1.000** | **1.000** | **1.000** | **1.000** | **0.000** | **1.000 / 0.000** | **1.000 / 0.000** | **1.000 / 0.000** | **1.000 / 0.000** |

*\*`claude_md` at an 8 KB tail window drops every `3-12m`, `1-2y`, and `2y+` competing chain out of context completely (0.000 Latest-Truth@1 and 0.000 R@5), while leaking 100% of superseded values on the `0-3m` chains that do fit.*
*Every indexed append-only baseline (`markdown_ripgrep`, `sqlite_fts5`, `sqlite_cosine`, and `sqlite_fts5_cosine_rrf`) leaks superseded competing values on **100%** of competing-value queries across all four age buckets (`0-3m` through `2y+`), whereas emnemo's deterministic keyed supersession delivers **1.000 Latest-Truth@1** and **0.000 Stale-Leak** across every age bucket.*

---

## Table 4: Rust Engine Scale, Latency, Storage & Guardrail Transparency (`v0.31.0`, Apple M1 Pro)

### 4a. Engine Scale Benchmarks (384-dim, AES-256-GCM, release build, `perf_v0.31.0.json`)

| Corpus Size | Disk (B/mem) | Open (raw key) | Open (Argon2id 64 MiB) | 1st Recall (p50 / p95) | Warm Recall (p50 / p95) | Single Write (durable) | Batch-100 Write (/mem) | Handle RSS |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **1,000** | 1,483 B | 0.38 ms | 16.20 ms | 0.65 / 0.74 ms | 0.23 / 0.26 ms | 15.93 ms (3 fsyncs) | 0.200 ms (3 fsyncs) | 3.8 MB |
| **10,000** | 1,394 B | 2.78 ms | 17.77 ms | 4.31 / 4.49 ms | 2.46 / 2.58 ms | 14.01 ms (3 fsyncs) | 0.229 ms (3 fsyncs) | 19.0 MB |
| **100,000** | 1,512 B | 25.73 ms | 40.56 ms | 12.03 / 13.41 ms | 2.54 / 3.90 ms | 13.58 ms (3 fsyncs) | 0.506 ms (3 fsyncs) | 111.8 MB |

- **Embedded LLM/tool result cache (`cargo bench --bench cache -- --quick`)**: Exact-key lookup **1.04 µs** (960K ops/s); exact-key write **162.9 µs** (strict) / **206.0 µs** (batched); 384-dim semantic cache lookup **365.4 µs** (2.74K ops/s); semantic write **176.1 µs**.
- **Warm handle layer ops (100K)**: `brief` (about + essence) **0.141 ms** warm (`104.1 ms` cold cache build); single-turn `ingest_thread` **0.200 ms** warm (`113.6 ms` cold); mobile `stats_summary` **0.589 ms** first call; mobile vector-budget cliffs (`16 MiB` / `4 MiB` at 100K): `indexed` mode **5.76 ms** / **5.82 ms** warm recall.

### 4b. Warm Handle vs. Cold CLI & `PreToolUse` Guardrail Breakdown (Track A, 346 live records)

| Operation | p50 | p95 | Notes |
|---|---:|---:|---|
| Warm handle recall (pre-embedded vector) | **0.165 ms** | 0.220 ms | Long-lived MCP server / Rust / Python / Node handle |
| Warm handle recall (incl. built-in 384-dim Candle embed) | **14.05 ms** | 15.97 ms | In-process `snowflake-arctic-embed-xs` on CPU |
| Cold CLI process spawn (`mnemo --version`) | **10.27 ms** | 11.02 ms | Baseline macOS process fork/exec |
| Cold CLI `mnemo recall --text` (raw key / Keychain) | **339.35 ms** | 340.62 ms | Spawn + load 91 MB Candle model + embed + search |
| Cold CLI `mnemo recall --text` (Argon2id passphrase) | **357.38 ms** | 357.87 ms | Raw-key cold CLI + ~18 ms Argon2id KDF |
| `PreToolUse` unanchored file no-op (warm sidecar Bloom) | **9.83 ms** | 10.69 ms | Zero brain open, zero `git` forks |
| `PreToolUse` anchored guardrail hit (1st edit in session) | **1,136.4 ms** | 1,143.9 ms | 335 B `[GUARDRAIL]` payload; runs per-ref `git log -1` drift check across anchored repo files on first un-deduped edit (subsequent edits in the same session short-circuit via sidecar dedupe) |

---

## Table 5: Local vs. Cloud Architecture & Capability Matrix (`v0.31.0`)

Cloud and LLM-extraction memory frameworks (`Mem0`, `claude-mem`) require live LLM API keys and non-deterministic judge prompts, so we keep them out of the offline deterministic harness and compare capabilities and operational costs factually below:

| Capability | `CLAUDE.md` | `notes/*.md` + `rg` | `SQLite` + RRF | `Mem0` (Cloud/OSS) | `claude-mem` | **`emnemo` v0.31.0 (`mnemo-engine`)** |
|---|---|---|---|---|---|---|
| Storage model | Plain markdown | Plain markdown folder | Unencrypted SQLite | Cloud / Postgres + Qdrant | Local SQLite + Chroma | **Single encrypted `.mnemo` file** |
| Encryption at rest | None | None | None (SQLCipher opt) | Provider-managed | None | **AES-256-GCM + Argon2id / OS Keychain / `0o600` keyfile** |
| External LLM API keys | None | None | None | Required (extraction + embed) | Required (Claude hooks/SDK) | **Zero API keys (built-in Candle embedder)** |
| Ongoing per-query cost | \$0 | \$0 | \$0 | LLM + vector DB usage | LLM summarization tokens | **\$0 (local single machine)** |
| Day-1 auto-bootstrap | Manual | Manual | Manual | Manual / API ingest | Session-by-session | **Zero-homework `mnemo absorb` & `import --from git` (commits, ADRs, Claude memory)** |
| Keyed supersession (0% stale leak) | Manual edits | Manual edits | Custom schema | LLM conflict merge | Append / summarize | **Built-in atomic `--key` chains + `commit` / `commit_deltas` + history** |
| Epistemic tiers & negative memory | None | None | None | None | None | **`[Fact]` / `[Unconfirmed]` / `[Hypothesis]` / `[Stale]`, `mnemo why`, deterministic `dead_end.*` / `lesson.*` auto-staging** |
| Readable wiki & diffable export | Native | Native | Export scripts | Web UI / API | Web UI | **5-file Obsidian/GitHub wiki mirror (`mnemo render --wiki`) + `export --git` (`docs/brain.md`) + `mnemo inspect`** |
| Pre-edit guardrails (`PreToolUse`) | Prompt rules only | None | None | None | Context injection | **Two-tier `[GUARDRAIL]` + `[HEADS-UP]` (<=600 B, Bloom fast no-op) + `policy.protect_read_only`** |
| Editors & Agent Runtimes | Per-editor files | Manual | Custom glue | SDK / MCP | Claude Code focused | **8 editors via `mnemo onboard` (incl. T3 Code) + drop-in OpenClaw (`openclaw plugins install npm:mnemo-engine`) & Hermes Agent (`pip install mnemo-engine`) plugins** |
| Crash safety & formal proofs | None | None | SQLite WAL | Depends on backend | SQLite WAL | **CoW WAL + CRC32C + 53 Kani CRDT sync proofs** |
| Offline reproducible benchmark | Yes | Yes | Yes | No (API dependent) | No (API dependent) | **Yes (Tracks A/B/C; `benchmarks/run.py --smoke` in CI)** |
