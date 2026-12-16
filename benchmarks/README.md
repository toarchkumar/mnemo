# emnemo Public Repeatable Benchmarks

Zero-API-key, deterministic, reproducible benchmark suite evaluating **emnemo (`v0.31.0+`, package `mnemo-engine`, CLI `mnemo`)** against five fair local baselines using identical embeddings.

## Tracks

### Track A — SWE Memory & Decision Provenance (offline, deterministic, CI-gated)
Evaluates a seeded multi-session software-engineering corpus (`benchmarks/corpus.py`, `seed=20261210`) containing `>= 340` live records across 12 subsystems, 24 multi-revision keyed decision chains (2–4 versions each), file-anchored confirmed `[Fact]` and `[Hypothesis]` records, and 300 archived turns (80% marker-only boilerplate) across **four labeled slices**:

1. **Semantic paraphrase** — natural-language questions with zero distinctive lexical overlap with the target memory (`Recall@5`, `MRR`).
2. **Exact identifier / symbol** — exact code symbols, finding IDs, wire tags, and error codes such as `RB-024.2`, `MNSYNC1`, `compute_preview_hash`, and `hook.guardrail-refs` (`Recall@1`, `Recall@5`).
3. **Decision supersession** — paired **Latest-Truth@1** and **Stale-Leak Rate** (% of top-5 returned entries that still surface superseded outdated versions as current).
4. **Abstention vs. grounded facts** — paired **`[Unknown]` Abstention Rate** on unanchored files and **False-Abstention Rate** on real anchored confirmed files (so abstention cannot be gamed).

All 6 local baselines (`benchmarks/baselines.py`) are evaluated apples-to-apples using the **exact same 384-dim embeddings** (`Snowflake/snowflake-arctic-embed-xs`, computed once via `mnemo_engine` built-in embedder):

1. `claude_md` — flat `CLAUDE.md` markdown file (evaluated at 4 KB / 8 KB / 16 KB context budgets + full dump size)
2. `markdown_ripgrep` — plain-text `notes/*.md` folder searched with `rg` (or stdlib Python regex fallback)
3. `sqlite_fts5` — stdlib `sqlite3` FTS5 BM25
4. `sqlite_cosine` — stdlib `sqlite3` with unencrypted `float32` cosine similarity
5. `sqlite_fts5_cosine_rrf` — **local hybrid steelman** (20-line Reciprocal Rank Fusion over SQLite FTS5 + cosine with identical embeddings)
6. `mnemo` — encrypted AES-256-GCM single-file **emnemo `v0.31.0`** (`mnemo-engine`, hybrid recall, keyed supersession, `mnemo why` strict `[Unknown]` abstention, `mnemo compact` marker-turn folding, warm handle + cold CLI latency breakdown, and `PreToolUse` no-op vs. guardrail hit latency)

### Track B — Public LongMemEval-S (optional `--longmemeval`, retrieval-only, zero API keys)
Evaluates public MIT **LongMemEval-S** (`xiaowu0162/longmemeval-cleaned`, `benchmarks/longmemeval.py`) strictly retrieval-only (`Recall@5` and `MRR` by official category: `single-session`, `multi-session`, `temporal-reasoning`, `knowledge-update`, plus abstention score separation AUROC) across `sqlite_fts5`, `sqlite_cosine`, `sqlite_fts5_cosine_rrf`, and `mnemo` using identical 384-dim embeddings.

> Track B never touches the network during `--smoke` or default Track A + Track C runs. Pass `--longmemeval` (or `--longmemeval-file <path>`) explicitly to run Track B.

### Track C — Longitudinal Fact-Age & Competing-Value Retrieval Delivery (`--track c`, wired into `--smoke` and `--full`, offline, zero API keys)
Evaluates a seeded chronological longitudinal corpus (`benchmarks/track_c.py`, `seed=20261210`) across **4 fact-age buckets** (`0-3m`, `3-12m`, `1-2y`, `2y+`) split into:

1. **Single-value stable facts** — facts never superseded over the timeline (`Latest-Truth@1` / `R@1`, `R@5`, `MRR`).
2. **Competing-value superseded chains** — 3-revision keyed decisions where older values remain in append-only corpora while emnemo's deterministic keyed supersession retires them (`Latest-Truth@1`, `R@5`, `Stale-Leak Rate` per bucket).

All 6 fair local baselines (`claude_md`, `markdown_ripgrep`, `sqlite_fts5`, `sqlite_cosine`, `sqlite_fts5_cosine_rrf` steelman, and `mnemo`) run on identical embeddings (64-dim deterministic hash in `--smoke` completing in `<= 2s`, 384-dim `Snowflake/snowflake-arctic-embed-xs` in `--full`).

> **Scope note:** Track C is a zero-API-key **retrieval delivery & stale-leak** evaluation — NOT an LLM reader QA benchmark. It measures whether the latest authoritative truth lands at Rank 1 / Top-5 and whether superseded competing values leak into the retrieved context window.

## Prerequisites

- `mnemo` CLI (`v0.31.0+`, e.g. `curl -fsSL https://emnemo.com/install.sh | sh`)
- `mnemo-engine` Python package (`pip install mnemo-engine`)
- Python 3.10+ (stdlib only — no extra Python dependencies required!)

## Commands

```bash
# 1. Fast offline CI self-test (<15s, Track A + Track C, deterministic hash embedder, zero downloads)
python3 benchmarks/run.py --smoke --mnemo-bin mnemo/target/debug/mnemo

# 1b. Standalone Track C longitudinal slice (<=2s in --smoke)
python3 benchmarks/run.py --track c --smoke --mnemo-bin mnemo/target/debug/mnemo

# 2. Full Track A + Track C run (real 384-dim built-in embedder, zero API keys)
python3 benchmarks/run.py --full \
  --output benchmarks/results/v0.31.0-local.json

# 3. Optional Track B public LongMemEval-S retrieval-only run (zero API keys)
python3 benchmarks/run.py --longmemeval --max-questions 100 \
  --output benchmarks/results/v0.31.0-longmemeval-local.json

# Or pass a pre-downloaded dataset file offline:
python3 benchmarks/run.py --longmemeval \
  --longmemeval-file /path/to/longmemeval_s_cleaned.json \
  --max-questions 150 \
  --output benchmarks/results/v0.31.0-longmemeval-local.json
```

## Recorded Results

- **Current (`v0.31.0`, Apple M1 Pro, `Snowflake/snowflake-arctic-embed-xs`, `seed=20261210`):**
  - `benchmarks/results/v0.31.0-apple-m1-pro.json` — Full Track A + Track C run (`mnemo 0.31.0`, `mnemo-engine 0.31.0`).
  - `benchmarks/results/v0.31.0-longmemeval-apple-m1-pro.json` — Track B LongMemEval-S retrieval-only run (`100/500` stratified questions, `mnemo 0.31.0`).
- **Historical baseline (`v0.26.0`, Apple M1 Pro):**
  - `benchmarks/results/v0.26.0-apple-m1-pro.json` — Track A (`mnemo 0.26.0`).
  - `benchmarks/results/v0.26.0-longmemeval-apple-m1-pro.json` — Track B (`mnemo 0.26.0`).

Every result JSON records hardware model, core count, RAM, OS/arch, git SHA, `mnemo` CLI & Python versions, dataset SHA-256 (Track B), RNG seed, and system load average, with zero secrets or local home usernames.
