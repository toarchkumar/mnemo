# emnemo Public Benchmarks (`v0.26.0`)

Reproducible, zero-API-key benchmarks measuring **emnemo `v0.26.0` ("Decision Provenance")** against five fair local baselines (including a 20-line unencrypted **SQLite FTS5 + cosine RRF** hybrid steelman) using identical 384-dim local embeddings (`Snowflake/snowflake-arctic-embed-xs`), plus fresh `v0.26.0` Rust engine performance at 1K / 10K / 100K memories.

Every number below comes directly from committed machine-readable JSON artifacts:
- Track A (SWE Memory & Decision Provenance): [`benchmarks/results/v0.26.0-apple-m1-pro.json`](../benchmarks/results/v0.26.0-apple-m1-pro.json)
- Track B (Public MIT LongMemEval-S retrieval-only): [`benchmarks/results/v0.26.0-longmemeval-apple-m1-pro.json`](../benchmarks/results/v0.26.0-longmemeval-apple-m1-pro.json)
- Engine micro/scale benchmarks (1K / 10K / 100K + cache): [`test/scripts/perf_v0.26.0.json`](../test/scripts/perf_v0.26.0.json)

---

## Where Baselines Win

Before looking at where emnemo wins, here is where simpler or unencrypted alternatives honestly beat emnemo:

- **Tiny, single-session repos (`CLAUDE.md`)**: When a repository has fewer than ~25 notes that fit inside a single 4 KB prompt header, a plain `CLAUDE.md` file needs zero tooling, zero binary installs, and zero query step (186 B/rec plaintext). emnemo pays off once a repo accumulates multi-session decisions, revisions, and cross-editor work where a full dump blows past prompt budgets (72 KB / ~18K tokens at 387 notes).
- **Raw unencrypted exact-ID substring scan (`ripgrep` / `SQLite FTS5`)**: On plain exact-identifier Recall@5 (`RB-024.2`, `MNSYNC1`, `compute_preview_hash`), lexical-only `markdown_ripgrep` and `sqlite_fts5` hit **1.000** vs. emnemo's **0.880** (and take 188–699 B/rec without vectors or encryption), though both collapse on zero-overlap semantic paraphrases (**0.200–0.280** R@5) and leak **31.9–32.5%** superseded stale entries.
- **Unversioned plaintext multi-session retrieval (`SQLite FTS5 + cosine RRF` steelman)**: On public MIT **LongMemEval-S** (plain chat transcripts with no keyed supersession, no encryption, and uncompressed `float32` vectors), a 20-line unencrypted RRF fusion over SQLite FTS5 + cosine edges encrypted `fp16` emnemo by **1.4 percentage points** on Overall Recall@5 (**0.900** vs. **0.886**) and **0.019** on MRR (**0.839** vs. **0.820**). On the same dataset, emnemo beats both single-signal baselines (`0.857` R@5) and outperforms RRF on **abstention score separation** by **+9.7 points AUROC** (**0.692** vs. **0.595**) while keeping every byte AES-256-GCM encrypted.
- **Cold one-shot CLI vs. warm handle**: Cold CLI invocations pay process startup + loading the 91 MB local Candle embedding model (**324 ms** raw key / **341 ms** Argon2id passphrase). Use the long-lived MCP server (`mnemo serve --mcp`) or a warm Rust/Python handle for sub-millisecond (**0.16–2.55 ms**) search.

---

## Hardware, Environment & Reproduction

| Field | Value |
|---|---|
| Machine | Apple M1 Pro, 8 cores, 16 GB RAM (`arm64`), macOS (`Darwin 25.6.0`) |
| Release & Commit | `mnemo 0.26.0` / `mnemo-engine 0.26.0` (tag `v0.26.0` `4e93e69`; suite run at `d1bea16` / `ed939e3`) |
| Shared Embedder | `Snowflake/snowflake-arctic-embed-xs` (384-dim, CLS pooling, arctic query prefix, zero API keys) |
| Track A Seed & Size | `seed=20261210` · 346 live records / 387 written (incl. 24 keyed supersession chains, 2–4 versions each) · 100 queries · 300 archived turns |
| Track B Dataset | Public MIT `xiaowu0162/longmemeval-cleaned` (`longmemeval_s_cleaned.json`, SHA-256 `d6f21ea9d60a0d56f34a05b609c79c88a451d2ae03597821ea3d5a9678c3a442`), deterministic stratified 100/500 questions (70 answerable across all 6 categories + all 30 abstention questions) |
| Load Average | Active workstation during runs: Track A `[18.30, 35.89, 29.72]`; `device_budget` start `[35.11, 22.11, 20.79]`; `cache` end `[14.79, 15.87, 17.81]` |

### Reproduce in One Command

```bash
# 1. Offline CI smoke check (<15s, zero network, zero model download)
python3 benchmarks/run.py --smoke --mnemo-bin mnemo/target/debug/mnemo

# 2. Full Track A suite (uses installed mnemo 0.26.0 + built-in 384-dim embedder)
python3 benchmarks/run.py --full --output benchmarks/results/local-track-a.json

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
| `markdown_ripgrep` | No | 0.200 | 0.180 | 0.800 | **1.000** | 0.792 | 0.325 | **1.000** | **0.000** | 510 B (~128 tok) | 188.4 |
| `sqlite_fts5` | No | 0.280 | 0.200 | **0.840** | **1.000** | 0.292 | 0.319 | **1.000** | **0.000** | 609 B (~152 tok) | 698.5 |
| `sqlite_cosine` | No | 0.400 | 0.238 | **0.840** | 0.880 | 0.542 | 0.300 | 0.000 | 0.000 | 645 B (~161 tok) | 2,106.2 |
| `sqlite_fts5_cosine_rrf` (steelman) | No | 0.400 | **0.340** | 0.800 | 0.920 | 0.333 | 0.333 | 0.000 | 0.000 | 641 B (~160 tok) | 2,550.7 |
| **`mnemo` v0.26.0** | **AES-256-GCM** | **0.480** | 0.318 | **0.840** | 0.880 | **0.958** | **0.000** | **1.000** | **0.000** | **716 B (~179 tok)** | **1,756.9** |

*\*`claude_md` at an 8 KB tail window fits only 45 of 387 records (0% of older chains remain in-window); full dump is **72,135 B (~18,034 tokens)** — emnemo budgeted recall injects **99.0% fewer tokens** than full `CLAUDE.md` and **91.1% fewer** than an 8 KB window.*
*†Encrypted `mnemo` (`1,756.9 B/rec`, including AES-256-GCM pages, fp16 vectors, BM25 index, and snapshots) is **31.1% smaller on disk** than unencrypted `sqlite_fts5_cosine_rrf` (`2,550.7 B/rec`) and **16.6% smaller** than unencrypted `sqlite_cosine` (`2,106.2 B/rec`).*

**Marker-turn folding (`mnemo compact`)**: Across 300 incrementally ingested session turns (240 marker-only tool/thinking turns + 60 substantive turns), `mnemo compact` folded **240 marker turns** for an **80.0% record reduction** (`300 -> 60` records). Because v0.24+ already omits vectors on marker-only turns at ingest time and 60 compressed turns sit near the v9 snapshot allocation granularity, raw file size changed from `458,752 B` to `475,136 B` (`-3.57%`) on this small 300-turn corpus; on legacy brains with embedded marker vectors, folding reclaims ~768 B/turn directly.

---

## Table 2: Track B — Public MIT LongMemEval-S (Retrieval-Only, Zero API Keys)

Evaluated on a deterministic stratified sample of **100 / 500** questions from `xiaowu0162/longmemeval-cleaned` (`seed=20261210`, covering **all 30 abstention `_abs` questions** and **70 answerable questions** balanced across every official category). All four systems share the exact same 384-dim `snowflake-arctic-embed-xs` session embeddings.

| System | Overall R@5 | Overall MRR | Single-Session R@5 | Multi-Session R@5 | Temporal R@5 | Knowledge-Update R@5 | Abstention AUROC |
|---|---:|---:|---:|---:|---:|---:|---:|
| `sqlite_fts5` | 0.857 | 0.793 | 0.800 | 0.833 | **1.000** | **0.917** | 0.655 |
| `sqlite_cosine` | 0.857 | 0.773 | 0.829 | **0.917** | 0.818 | **0.917** | **0.701** |
| `sqlite_fts5_cosine_rrf` (steelman) | **0.900** | **0.839** | **0.886** | 0.833 | **1.000** | **0.917** | 0.595 |
| **`mnemo` v0.26.0 (AES-256-GCM + fp16)** | 0.886 | 0.820 | 0.857 | 0.833 | **1.000** | **0.917** | 0.692 |

*Key takeaway*: Plaintext unencrypted `sqlite_fts5_cosine_rrf` holds a modest +1.4pp R@5 lead on unversioned chat transcripts, while rank-only RRF discards cosine magnitude and drops **9.7 points AUROC** on abstention separation (`0.595` vs. emnemo's `0.692`).

---

## Table 3: Latency, Storage & Guardrail Transparency (`v0.26.0`, Apple M1 Pro)

### 3a. Engine Scale Benchmarks (384-dim, AES-256-GCM, release build)

| Corpus Size | Disk (B/mem) | Open (raw key) | Open (Argon2id 64 MiB) | 1st Recall (p50 / p95) | Warm Recall (p50 / p95) | Single Write (durable) | Batch-100 Write (/mem) | Handle RSS |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| **1,000** | 1,483 B | 0.36 ms | 15.65 ms | 0.64 / 0.76 ms | 0.23 / 0.28 ms | 14.22 ms (3 fsyncs) | 0.200 ms (3 fsyncs) | 3.8 MB |
| **10,000** | 1,394 B | 2.83 ms | 18.21 ms | 4.39 / 4.69 ms | 2.41 / 2.59 ms | 11.98 ms (3 fsyncs) | 0.160 ms (3 fsyncs) | 20.1 MB |
| **100,000** | 1,512 B | 26.13 ms | 40.83 ms | 12.32 / 13.53 ms | 2.55 / 3.67 ms | 14.48 ms (3 fsyncs) | 0.338 ms (3 fsyncs) | 112.9 MB |

- **Embedded LLM/tool result cache (`cargo bench --bench cache`)**: Exact-key lookup **1.07 µs** (936K ops/s); exact-key write **168.5 µs**; 384-dim semantic cache lookup **369.4 µs** (2.7K ops/s); semantic write **178.1 µs**.
- **Warm handle layer ops (100K)**: `brief` (about + essence) **0.133 ms** warm (`107.8 ms` cold cache build); single-turn `ingest_thread` **0.018 ms** warm (`117.4 ms` cold).

### 3b. Warm Handle vs. Cold CLI & `PreToolUse` Guardrail Breakdown (Track A, 346 live records)

| Operation | p50 | p95 | Notes |
|---|---:|---:|---|
| Warm handle recall (pre-embedded vector) | **0.162 ms** | 0.213 ms | Long-lived MCP server / Rust / Python handle |
| Warm handle recall (incl. built-in 384-dim Candle embed) | **13.90 ms** | 15.28 ms | In-process `snowflake-arctic-embed-xs` on CPU |
| Cold CLI process spawn (`mnemo --version`) | **10.88 ms** | 12.31 ms | Baseline macOS process fork/exec |
| Cold CLI `mnemo recall --text` (raw key / Keychain) | **324.15 ms** | 327.87 ms | Spawn + load 91 MB Candle model + embed + search |
| Cold CLI `mnemo recall --text` (Argon2id passphrase) | **341.38 ms** | 343.95 ms | Raw-key cold CLI + ~17 ms Argon2id KDF |
| `PreToolUse` unanchored file no-op (warm sidecar Bloom) | **9.59 ms** | 10.57 ms | Zero brain open, zero `git` forks (`4.83 ms` on quieter smoke run) |
| `PreToolUse` anchored guardrail hit (1st edit in session) | **1,113.0 ms** | 1,141.5 ms | 335 B `[GUARDRAIL]` payload; runs per-ref `git log -1` drift check across all anchored repo files on first un-deduped edit (subsequent edits in the same session short-circuit via sidecar dedupe) |

---

## Table 4: Local vs. Cloud Architecture & Cost Matrix

Cloud and LLM-extraction memory frameworks (`Mem0`, `claude-mem`) require live LLM API keys and non-deterministic judge prompts, so we keep them out of the offline deterministic harness and compare capabilities and operational costs factually below:

| Capability | `CLAUDE.md` | `notes/*.md` + `rg` | `SQLite` + RRF | `Mem0` (Cloud/OSS) | `claude-mem` | **`mnemo` v0.26.0** |
|---|---|---|---|---|---|---|
| Storage model | Plain markdown | Plain markdown folder | Unencrypted SQLite | Cloud / Postgres + Qdrant | Local SQLite + Chroma | **Single encrypted `.mnemo` file** |
| Encryption at rest | None | None | None (SQLCipher opt) | Provider-managed | None | **AES-256-GCM + Argon2id / OS Keychain** |
| External LLM API keys | None | None | None | Required (extraction + embed) | Required (Claude hooks/SDK) | **Zero API keys (built-in Candle embedder)** |
| Ongoing per-query cost | \$0 | \$0 | \$0 | LLM + vector DB usage | LLM summarization tokens | **\$0 (local single machine)** |
| Keyed supersession (0% stale leak) | Manual edits | Manual edits | Custom schema | LLM conflict merge | Append / summarize | **Built-in atomic `--key` chains + history** |
| Epistemic tiers & `[Unknown]` | None | None | None | None | None | **`[Fact]` / `[Unconfirmed]` / `[Hypothesis]` / `[Stale]` + `mnemo why`** |
| Pre-edit guardrails (`PreToolUse`) | Prompt rules only | None | None | None | Context injection | **Confirmed `[Fact]` guardrails (<=600 B, Bloom fast no-op)** |
| Multi-editor sharing | Per-editor files | Manual | Custom glue | SDK / MCP | Claude Code focused | **7 editors via 1 command (`mnemo onboard`)** |
| Crash safety & formal proofs | None | None | SQLite WAL | Depends on backend | SQLite WAL | **CoW WAL + CRC32C + 53 Kani CRDT sync proofs** |
| Offline reproducible benchmark | Yes | Yes | Yes | No (API dependent) | No (API dependent) | **Yes (`benchmarks/run.py --smoke` in CI)** |
