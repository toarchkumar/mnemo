"""Track C — Longitudinal Fact-Age & Competing-Value Benchmark (v0.29.0, REV-037.2, REV-038.2).

METHODOLOGY NOTE (HONEST SCOPE):
Track C is a zero-API-key, deterministic **retrieval delivery & stale-leak**
evaluation (NOT an LLM reader QA benchmark). It measures whether each local
memory baseline delivers the latest authoritative fact at Rank 1 / Top-5 and
whether superseded competing values leak into the Top-5 retrieved context across
four longitudinal fact-age buckets (`0-3m`, `3-12m`, `1-2y`, `2y+`), split into:

  1. `single_value`    — stable facts never superseded over the timeline
  2. `competing_value` — multi-revision keyed facts (2-3 revisions) where older
                         values remain in append-only corpora while MNemo's
                         deterministic keyed supersession retires them.

ALL six fair local baselines are evaluated on identical embeddings
(`DeterministicHashEmbedder` in `--smoke`, 384-dim `Snowflake/snowflake-arctic-embed-xs`
in `--full`, zero external API keys):
  1. `claude_md`             (flat CLAUDE.md, newest-tail 8KB window)
  2. `markdown_ripgrep`      (plain-text notes/*.md + rg/regex)
  3. `sqlite_fts5`           (stdlib sqlite3 FTS5 BM25)
  4. `sqlite_cosine`         (stdlib sqlite3 + unencrypted float32 cosine)
  5. `sqlite_fts5_cosine_rrf` (local hybrid steelman: RRF over FTS5 + cosine)
  6. `mnemo`                 (encrypted AES-256-GCM single-file mnemo v0.29.0)
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import random
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .baselines import (
    ClaudeMdBaseline,
    MarkdownRipgrepBaseline,
    SqliteLocalBaselines,
    make_embedder,
)
from .corpus import DEFAULT_SEED, MemoryRecord

AGE_BUCKETS: Tuple[str, ...] = ("0-3m", "3-12m", "1-2y", "2y+")

# Fixed corpus horizon (days from epoch day 0 to "now" = day 1200, ~3.3 years).
HORIZON_DAYS = 1200

# Age ranges in days before HORIZON_DAYS for each bucket.
_BUCKET_AGE_DAYS: Dict[str, Tuple[int, int]] = {
    "0-3m": (5, 80),
    "3-12m": (105, 340),
    "1-2y": (385, 700),
    "2y+": (760, 1140),
}

_SINGLE_TEMPLATES: Tuple[Tuple[str, str, str, str], ...] = (
    (
        "auth",
        "jwt_leeway_{tag}",
        "Auth token verifier {tag} enforces clock-skew leeway of {val} seconds with strict issuer pinning.",
        "What clock-skew leeway does auth verifier {tag} enforce?",
    ),
    (
        "storage",
        "wal_checkpoint_{tag}",
        "Storage engine {tag} checkpoints the write-ahead log every {val} committed pages using fsync barriers.",
        "How often does storage engine {tag} checkpoint the write-ahead log?",
    ),
    (
        "billing",
        "invoice_grace_{tag}",
        "Billing service {tag} holds failed subscription renewals in a {val}-day grace period before suspension.",
        "What grace period does billing service {tag} use for failed renewals?",
    ),
    (
        "search",
        "ann_rerank_{tag}",
        "Vector index {tag} expands each partition probe with a {val}x exact cosine rerank window.",
        "What exact cosine rerank factor does vector index {tag} apply?",
    ),
    (
        "infra",
        "canary_bake_{tag}",
        "Deployment pipeline {tag} requires a {val}-minute zero-5xx canary bake before regional promotion.",
        "How long is the canary bake required by deployment pipeline {tag}?",
    ),
    (
        "security",
        "key_rotation_{tag}",
        "Key management module {tag} rotates envelope wrapping keys every {val} days with zero-downtime overlap.",
        "What key rotation cadence does security module {tag} enforce?",
    ),
)

_COMPETING_TEMPLATES: Tuple[Tuple[str, str, str, str, str, str], ...] = (
    (
        "cache",
        "decision.cache-ttl-{tag}",
        "Cache policy {tag} sets session response TTL to {v1} seconds (legacy baseline).",
        "Cache policy {tag} updated session response TTL to {v2} seconds after latency review.",
        "Cache policy {tag} final authoritative setting: session response TTL is {v3} seconds.",
        "What is the current session response TTL for cache policy {tag}?",
    ),
    (
        "db",
        "decision.pool-limit-{tag}",
        "Database pool {tag} initially capped worker connections at {v1} sockets per replica.",
        "Database pool {tag} temporarily increased worker connections to {v2} sockets during load test.",
        "Database pool {tag} current production limit is {v3} sockets per replica.",
        "What is the current worker connection limit for database pool {tag}?",
    ),
    (
        "api",
        "decision.rate-quota-{tag}",
        "Gateway quota {tag} started with {v1} requests per minute for standard API keys.",
        "Gateway quota {tag} revised standard API key burst to {v2} requests per minute.",
        "Gateway quota {tag} authoritative limit is {v3} requests per minute for standard API keys.",
        "What is the current rate limit for gateway quota {tag}?",
    ),
    (
        "sync",
        "decision.sync-batch-{tag}",
        "Sync worker {tag} shipped with {v1} delta records per encrypted frame.",
        "Sync worker {tag} adjusted encrypted frame sizing to {v2} delta records after mobile profiling.",
        "Sync worker {tag} current standard is {v3} delta records per encrypted frame.",
        "How many delta records per encrypted frame does sync worker {tag} currently use?",
    ),
    (
        "telemetry",
        "decision.sample-rate-{tag}",
        "Trace sampler {tag} originally recorded {v1}% of production spans.",
        "Trace sampler {tag} lowered sampling to {v2}% to curb ingestion costs.",
        "Trace sampler {tag} current production target is {v3}% of spans.",
        "What is the current production sampling rate for trace sampler {tag}?",
    ),
    (
        "backups",
        "decision.snapshot-keep-{tag}",
        "Backup retention {tag} initially kept {v1} rolling encrypted snapshots.",
        "Backup retention {tag} changed rolling encrypted snapshot count to {v2}.",
        "Backup retention {tag} authoritative policy retains {v3} rolling encrypted snapshots.",
        "How many rolling encrypted snapshots does backup retention {tag} currently keep?",
    ),
)

_FILLER_TOPICS: Tuple[str, ...] = (
    "CI runner cache maintenance note for build shard",
    "Weekly dependency audit summary for internal tooling",
    "Release checklist verification note for staging environment",
    "Routine log rotation confirmation for worker pool",
    "Documentation formatting pass for contributor guide",
    "Local benchmark profiling snapshot for query planner",
)


@dataclass(frozen=True)
class LongitudinalQuery:
    """One labeled Track C longitudinal query."""

    query_id: str
    age_bucket: str  # "0-3m" | "3-12m" | "1-2y" | "2y+"
    split: str  # "single_value" | "competing_value"
    query: str
    expected_doc_id: str
    stale_doc_ids: Tuple[str, ...] = ()


@dataclass
class TrackCCorpus:
    """Chronologically ordered longitudinal corpus + labeled queries."""

    seed: int
    mode: str  # "smoke" | "full"
    records: List[MemoryRecord]
    queries: List[LongitudinalQuery]


def build_track_c_corpus(seed: int = DEFAULT_SEED, smoke: bool = False) -> TrackCCorpus:
    """Build a deterministic chronological longitudinal corpus across 4 age buckets."""
    rng = random.Random(seed + 290)
    per_bucket = 2 if smoke else 6
    filler_count = 36 if smoke else 160

    records: List[MemoryRecord] = []
    queries: List[LongitudinalQuery] = []

    for b_idx, bucket in enumerate(AGE_BUCKETS):
        min_age, max_age = _BUCKET_AGE_DAYS[bucket]

        # 1. Single-value stable facts (never superseded)
        for i in range(per_bucket):
            sub, tag_fmt, content_fmt, query_fmt = _SINGLE_TEMPLATES[i % len(_SINGLE_TEMPLATES)]
            tag = f"{bucket.replace('+', 'plus').replace('-', '_')}_s{i}"
            val = 15 + ((b_idx * 17 + i * 11 + rng.randint(1, 9)) % 90)
            age_days = rng.randint(min_age, max_age)
            day_offset = HORIZON_DAYS - age_days
            doc_id = f"tc_single_{b_idx}_{i}"
            key = f"fact.{tag_fmt.format(tag=tag)}"
            records.append(
                MemoryRecord(
                    doc_id=doc_id,
                    content=content_fmt.format(tag=tag, val=val),
                    memory_type="semantic",
                    key=key,
                    subsystem=sub,
                    day_offset=day_offset,
                )
            )
            queries.append(
                LongitudinalQuery(
                    query_id=f"q_single_{b_idx}_{i}",
                    age_bucket=bucket,
                    split="single_value",
                    query=query_fmt.format(tag=tag),
                    expected_doc_id=doc_id,
                )
            )

        # 2. Competing-value superseded chains (3 revisions per key)
        for i in range(per_bucket):
            sub, key_fmt, c1_fmt, c2_fmt, c3_fmt, query_fmt = _COMPETING_TEMPLATES[
                i % len(_COMPETING_TEMPLATES)
            ]
            tag = f"{bucket.replace('+', 'plus').replace('-', '_')}_c{i}"
            key = key_fmt.format(tag=tag)
            v1 = 10 + i * 5
            v2 = v1 + 25
            v3 = v2 + 40
            age_days = rng.randint(min_age, max_age)
            latest_day = HORIZON_DAYS - age_days
            d1_id = f"tc_comp_{b_idx}_{i}_v1"
            d2_id = f"tc_comp_{b_idx}_{i}_v2"
            d3_id = f"tc_comp_{b_idx}_{i}_v3"
            records.append(
                MemoryRecord(
                    doc_id=d1_id,
                    content=c1_fmt.format(tag=tag, v1=v1),
                    memory_type="semantic",
                    key=key,
                    is_superseded=True,
                    superseded_by=d2_id,
                    subsystem=sub,
                    day_offset=max(1, latest_day - 20),
                )
            )
            records.append(
                MemoryRecord(
                    doc_id=d2_id,
                    content=c2_fmt.format(tag=tag, v2=v2),
                    memory_type="semantic",
                    key=key,
                    is_superseded=True,
                    superseded_by=d3_id,
                    subsystem=sub,
                    day_offset=max(2, latest_day - 10),
                )
            )
            records.append(
                MemoryRecord(
                    doc_id=d3_id,
                    content=c3_fmt.format(tag=tag, v3=v3),
                    memory_type="semantic",
                    key=key,
                    is_superseded=False,
                    subsystem=sub,
                    day_offset=latest_day,
                )
            )
            queries.append(
                LongitudinalQuery(
                    query_id=f"q_comp_{b_idx}_{i}",
                    age_bucket=bucket,
                    split="competing_value",
                    query=query_fmt.format(tag=tag),
                    expected_doc_id=d3_id,
                    stale_doc_ids=(d1_id, d2_id),
                )
            )

    # 3. Longitudinal chronological filler across the timeline so flat CLAUDE.md
    #    tail-windowing experiences realistic age dilution for older buckets.
    for j in range(filler_count):
        topic = _FILLER_TOPICS[j % len(_FILLER_TOPICS)]
        day_offset = int((j / max(1, filler_count - 1)) * (HORIZON_DAYS - 2)) + 1
        records.append(
            MemoryRecord(
                doc_id=f"tc_filler_{j:03d}",
                content=(
                    f"{topic} #{j:03d} on day {day_offset}: status nominal, "
                    f"checksum batch-{j:03d}-ok, no operator intervention required."
                ),
                memory_type="episodic",
                key=None,
                subsystem="ops",
                day_offset=day_offset,
            )
        )

    # Chronological write order (oldest first -> newest last) so keyed supersession
    # replays v1 -> v2 -> v3 and CLAUDE.md tail-window keeps newest records.
    records.sort(key=lambda r: (r.day_offset, r.doc_id))
    return TrackCCorpus(
        seed=seed,
        mode="smoke" if smoke else "full",
        records=records,
        queries=queries,
    )


def _score_queries(
    queries: Sequence[LongitudinalQuery],
    results_by_qid: Dict[str, List[str]],
) -> Dict[str, Any]:
    """Compute Latest-Truth@1, R@5, MRR, and Stale-Leak Rate per bucket and split."""

    def _agg(subset: Sequence[LongitudinalQuery], include_stale: bool) -> Dict[str, Any]:
        n = len(subset)
        if n == 0:
            base: Dict[str, Any] = {
                "count": 0,
                "latest_truth_at_1": 0.0,
                "r_at_5": 0.0,
                "mrr": 0.0,
            }
            if include_stale:
                base["stale_leak_rate"] = 0.0
            return base
        r1 = 0
        r5 = 0
        mrr = 0.0
        stale_leaks = 0
        for q in subset:
            top5 = results_by_qid.get(q.query_id, [])[:5]
            if top5 and top5[0] == q.expected_doc_id:
                r1 += 1
            if q.expected_doc_id in top5:
                r5 += 1
                rank = top5.index(q.expected_doc_id) + 1
                mrr += 1.0 / rank
            if include_stale and q.stale_doc_ids:
                stale_set = set(q.stale_doc_ids)
                if any(doc_id in stale_set for doc_id in top5):
                    stale_leaks += 1
        out: Dict[str, Any] = {
            "count": n,
            "latest_truth_at_1": round(r1 / n, 4),
            "r_at_5": round(r5 / n, 4),
            "mrr": round(mrr / n, 4),
        }
        if include_stale:
            out["stale_leak_rate"] = round(stale_leaks / n, 4)
        return out

    by_bucket: Dict[str, Dict[str, Any]] = {}
    for bucket in AGE_BUCKETS:
        b_single = [q for q in queries if q.age_bucket == bucket and q.split == "single_value"]
        b_comp = [q for q in queries if q.age_bucket == bucket and q.split == "competing_value"]
        by_bucket[bucket] = {
            "single_value": _agg(b_single, include_stale=False),
            "competing_value": _agg(b_comp, include_stale=True),
        }

    all_single = [q for q in queries if q.split == "single_value"]
    all_comp = [q for q in queries if q.split == "competing_value"]
    return {
        "overall": {
            "single_value": _agg(all_single, include_stale=False),
            "competing_value": _agg(all_comp, include_stale=True),
        },
        "by_age_bucket": by_bucket,
    }


def _eval_mnemo_track_c(
    tmpdir: Path,
    records: Sequence[MemoryRecord],
    doc_vectors: Sequence[Sequence[float]],
    queries: Sequence[LongitudinalQuery],
    query_vectors: Sequence[Sequence[float]],
) -> Dict[str, List[str]]:
    """Run real encrypted single-file mnemo_engine with keyed supersession & hybrid recall."""
    import mnemo_engine  # type: ignore

    dims = len(doc_vectors[0]) if doc_vectors else 64
    key = mnemo_engine.generate_key()
    db_path = tmpdir / "track_c.mnemo"
    ulid_to_doc: Dict[str, str] = {}

    with mnemo_engine.open_with_key(str(db_path), key, dimensions=dims) as db:
        for rec, vec in zip(records, doc_vectors):
            res = db.remember(
                rec.content,
                rec.memory_type,
                list(vec),
                metadata={"bench_doc_id": rec.doc_id},
                key=rec.key,
            )
            uid = res["id"] if isinstance(res, dict) else str(res)
            ulid_to_doc[uid] = rec.doc_id
        db.flush()

        out: Dict[str, List[str]] = {}
        for q, qv in zip(queries, query_vectors):
            resp = db.recall(list(qv), top_k=5, track_access=False, keywords=q.query)
            hits = resp["hits"] if isinstance(resp, dict) else resp
            ids: List[str] = []
            for h in hits:
                meta = h.get("metadata") or {}
                uid = h.get("id", "")
                ids.append(meta.get("bench_doc_id") or ulid_to_doc.get(uid, uid))
            out[q.query_id] = ids
        return out


def run_track_c(
    seed: int = DEFAULT_SEED,
    smoke: bool = False,
    embedder: Optional[Any] = None,
) -> Dict[str, Any]:
    """Run Track C longitudinal retrieval delivery & stale-leak evaluation across all 6 baselines."""
    t_start = time.perf_counter()
    corpus = build_track_c_corpus(seed=seed, smoke=smoke)

    owned_embedder = embedder is None
    emb = make_embedder(smoke=smoke) if owned_embedder else embedder
    try:
        doc_texts = [r.content for r in corpus.records]
        query_texts = [q.query for q in corpus.queries]
        doc_vectors = emb.embed_documents(doc_texts)
        query_vectors = emb.embed_queries(query_texts)

        with tempfile.TemporaryDirectory(prefix="mnemo-track-c-") as tmp:
            tpath = Path(tmp)
            claude_md = ClaudeMdBaseline(tpath, corpus.records)
            md_rg = MarkdownRipgrepBaseline(tpath, corpus.records)
            sql = SqliteLocalBaselines(tpath, corpus.records, doc_vectors)

            # Evaluate all 6 baselines on identical records and identical vectors.
            # CLAUDE.md uses an 8KB newest-tail prompt window (realistic flat-file cap).
            claude_budget = 4_096 if smoke else 8_192
            res_claude: Dict[str, List[str]] = {}
            res_md: Dict[str, List[str]] = {}
            res_fts: Dict[str, List[str]] = {}
            res_cos: Dict[str, List[str]] = {}
            res_rrf: Dict[str, List[str]] = {}

            for q, qv in zip(corpus.queries, query_vectors):
                c_ids, _ = claude_md.search_with_budget(q.query, claude_budget, top_k=5)
                res_claude[q.query_id] = c_ids
                res_md[q.query_id] = md_rg.search(q.query, top_k=5)
                res_fts[q.query_id] = sql.search_fts5(q.query, top_k=5)
                res_cos[q.query_id] = sql.search_cosine(qv, top_k=5)
                res_rrf[q.query_id] = sql.search_rrf(q.query, qv, top_k=5)

            sql.close()
            res_mnemo = _eval_mnemo_track_c(
                tpath, corpus.records, doc_vectors, corpus.queries, query_vectors
            )

        elapsed = round(time.perf_counter() - t_start, 3)
        return {
            "name": "Longitudinal Fact-Age & Competing-Value Retrieval Delivery",
            "methodology": (
                "Zero-API-key deterministic retrieval delivery & stale-leak evaluation "
                "(NOT LLM reader QA). Evaluates all 6 local baselines on identical embeddings "
                "across 4 fact-age buckets (0-3m, 3-12m, 1-2y, 2y+) split into single-value "
                "vs competing-value (superseded) queries."
            ),
            "mode": corpus.mode,
            "seed": corpus.seed,
            "embedder": getattr(emb, "name", "unknown"),
            "dimensions": getattr(emb, "dimensions", len(doc_vectors[0]) if doc_vectors else 0),
            "age_buckets": list(AGE_BUCKETS),
            "total_records": len(corpus.records),
            "total_queries": len(corpus.queries),
            "claude_md_budget_bytes": claude_budget,
            "elapsed_secs": elapsed,
            "baselines": {
                "claude_md": _score_queries(corpus.queries, res_claude),
                "markdown_ripgrep": _score_queries(corpus.queries, res_md),
                "sqlite_fts5": _score_queries(corpus.queries, res_fts),
                "sqlite_cosine": _score_queries(corpus.queries, res_cos),
                "sqlite_fts5_cosine_rrf": _score_queries(corpus.queries, res_rrf),
                "mnemo": _score_queries(corpus.queries, res_mnemo),
            },
        }
    finally:
        if owned_embedder and hasattr(emb, "close"):
            emb.close()
