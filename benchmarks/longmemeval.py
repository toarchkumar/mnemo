"""Track B: Deterministic retrieval-only LongMemEval-S evaluator (REV-032.1).

Evaluates public MIT LongMemEval-S (`xiaowu0162/longmemeval-cleaned`) with ZERO
LLM API keys: scores Recall@5 and MRR against official `answer_session_ids` by
official `question_type` category, plus abstention score separation (`_abs`
questions) across:
  1. sqlite_fts5
  2. sqlite_cosine
  3. sqlite_fts5_cosine_rrf (local hybrid steelman)
  4. mnemo (v0.26.0 encrypted single-file hybrid recall)

All vector/hybrid systems use the EXACT SAME 384-dim local embeddings computed
via `mnemo_engine` built-in embedder (`Snowflake/snowflake-arctic-embed-xs`).

IMPORTANT: NEVER fetches network data during offline `--smoke` or default Track A
runs; requires explicit `--longmemeval` (or local `--longmemeval-file <path>`).
"""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import random
import sqlite3
import subprocess
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .baselines import (
    BuiltinMnemoEmbedder,
    DeterministicHashEmbedder,
    _dot,
    _fts5_match_expr,
    _pack_f32,
)
from .corpus import DEFAULT_SEED

LONGMEMEVAL_S_URL = (
    "https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned/resolve/main/"
    "longmemeval_s_cleaned.json"
)


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def ensure_longmemeval_dataset(
    local_file: Optional[str] = None,
    cache_dir: Optional[Path] = None,
) -> Tuple[Path, str]:
    """Return `(dataset_path, sha256)`. Only downloads over HTTPS when explicitly
    called by `--longmemeval` and `local_file` is not already present."""
    if local_file:
        p = Path(local_file).expanduser().resolve()
        if not p.is_file():
            raise FileNotFoundError(f"--longmemeval-file not found: {local_file}")
        return p, _sha256_file(p)

    cdir = cache_dir or Path(tempfile.gettempdir()) / "mnemo-bench-datasets"
    cdir.mkdir(parents=True, exist_ok=True)
    target = cdir / "longmemeval_s_cleaned.json"
    if not target.is_file() or target.stat().st_size < 100_000:
        tmp = target.with_suffix(".json.part")
        proc = subprocess.run(
            ["curl", "-fsSL", LONGMEMEVAL_S_URL, "-o", str(tmp)],
            text=True,
            capture_output=True,
        )
        if proc.returncode != 0:
            tmp.unlink(missing_ok=True)
            raise RuntimeError(
                f"Failed to download LongMemEval-S from {LONGMEMEVAL_S_URL}: {proc.stderr.strip()}"
            )
        tmp.replace(target)
    return target, _sha256_file(target)


def _format_session_text(session_turns: Sequence[Dict[str, Any]], session_date: str, max_chars: int = 2400) -> str:
    """Concatenate a LongMemEval haystack session into one retrievable passage."""
    parts: List[str] = []
    if session_date:
        parts.append(f"[{session_date}]")
    for turn in session_turns:
        role = str(turn.get("role", "user"))
        content = str(turn.get("content", "")).strip()
        if content:
            parts.append(f"{role}: {content}")
    text = "\n".join(parts)
    if len(text) > max_chars:
        text = text[:max_chars]
    return text


def _stratified_sample(
    items: Sequence[Dict[str, Any]], max_questions: Optional[int], seed: int
) -> List[Dict[str, Any]]:
    if max_questions is None or max_questions >= len(items):
        return list(items)
    rng = random.Random(seed)
    buckets: Dict[str, List[Dict[str, Any]]] = {}
    for item in items:
        is_abs = str(item.get("question_id", "")).endswith("_abs")
        key = f"{item.get('question_type', 'unknown')}::{'abs' if is_abs else 'ans'}"
        buckets.setdefault(key, []).append(item)
    for b in buckets.values():
        rng.shuffle(b)
    selected: List[Dict[str, Any]] = []
    keys = sorted(buckets.keys())
    idx = 0
    while len(selected) < max_questions:
        progressed = False
        for k in keys:
            b = buckets[k]
            if idx < len(b):
                selected.append(b[idx])
                progressed = True
                if len(selected) >= max_questions:
                    break
        if not progressed:
            break
        idx += 1
    return selected


def _auroc(pos_scores: Sequence[float], neg_scores: Sequence[float]) -> float:
    """Exact Mann-Whitney AUROC (1.0 = perfect separation, 0.5 = random)."""
    if not pos_scores or not neg_scores:
        return 0.5
    wins = 0.0
    total = len(pos_scores) * len(neg_scores)
    for p in pos_scores:
        for n in neg_scores:
            if p > n:
                wins += 1.0
            elif p == n:
                wins += 0.5
    return round(wins / total, 4)


def run_track_b_longmemeval(
    local_file: Optional[str] = None,
    max_questions: Optional[int] = None,
    seed: int = DEFAULT_SEED,
    smoke: bool = False,
) -> Dict[str, Any]:
    """Run retrieval-only Track B evaluation on LongMemEval-S."""
    import mnemo_engine  # type: ignore

    ds_path, ds_sha256 = ensure_longmemeval_dataset(local_file=local_file)
    raw_items: List[Dict[str, Any]] = json.loads(ds_path.read_text(encoding="utf-8"))
    total_available = len(raw_items)
    items = _stratified_sample(raw_items, max_questions, seed)

    embedder = DeterministicHashEmbedder() if smoke else BuiltinMnemoEmbedder()
    dims = embedder.dimensions
    t0 = time.perf_counter()

    # Track per-system, per-category metrics.
    systems = ("sqlite_fts5", "sqlite_cosine", "sqlite_fts5_cosine_rrf", "mnemo")
    cat_stats: Dict[str, Dict[str, Dict[str, float]]] = {s: {} for s in systems}
    ans_top1: Dict[str, List[float]] = {s: [] for s in systems}
    abs_top1: Dict[str, List[float]] = {s: [] for s in systems}

    def _record(sys_name: str, cat: str, hit5: bool, rr: float) -> None:
        c = cat_stats[sys_name].setdefault(cat, {"n": 0.0, "r5": 0.0, "mrr": 0.0})
        c["n"] += 1.0
        c["r5"] += 1.0 if hit5 else 0.0
        c["mrr"] += rr

    try:
        with tempfile.TemporaryDirectory(prefix="mnemo-bench-lme-") as td:
            tmpdir = Path(td)
            for qi, item in enumerate(items):
                qid = str(item.get("question_id", f"q-{qi}"))
                qtype = str(item.get("question_type", "unknown"))
                question = str(item.get("question", "")).strip()
                is_abs = qid.endswith("_abs")
                answer_sids = set(str(s) for s in (item.get("answer_session_ids") or []))

                haystack_sids = [str(s) for s in (item.get("haystack_session_ids") or [])]
                haystack_dates = [str(d) for d in (item.get("haystack_dates") or [])]
                haystack_sessions = item.get("haystack_sessions") or []

                # Build unique session passages for this question's haystack.
                passages: List[Tuple[str, str]] = []
                seen_sids = set()
                for idx, (sid, turns) in enumerate(zip(haystack_sids, haystack_sessions)):
                    if sid in seen_sids:
                        continue
                    seen_sids.add(sid)
                    sdate = haystack_dates[idx] if idx < len(haystack_dates) else ""
                    passages.append((sid, _format_session_text(turns, sdate)))
                if not passages:
                    continue

                doc_texts = [p[1] for p in passages]
                doc_vecs = embedder.embed_documents(doc_texts)
                q_vec = embedder.embed_queries([question])[0]

                # 1) SQLite in-memory FTS5 + cosine + RRF
                conn = sqlite3.connect(":memory:")
                conn.execute(
                    "CREATE VIRTUAL TABLE docs_fts USING fts5(sid UNINDEXED, content)"
                )
                for (sid, txt) in passages:
                    conn.execute("INSERT INTO docs_fts VALUES (?, ?)", (sid, txt))

                # FTS5 ranking
                expr = _fts5_match_expr(question)
                fts_rows: List[Tuple[str, float]] = []
                if expr:
                    try:
                        fts_rows = [
                            (r[0], float(-r[1]))
                            for r in conn.execute(
                                "SELECT sid, bm25(docs_fts) FROM docs_fts WHERE docs_fts MATCH ? ORDER BY bm25(docs_fts) LIMIT 25",
                                (expr,),
                            ).fetchall()
                        ]
                    except sqlite3.OperationalError:
                        fts_rows = []
                conn.close()

                fts_ids = [sid for sid, _ in fts_rows[:5]]
                fts_top1 = fts_rows[0][1] if fts_rows else 0.0

                # Cosine ranking
                cos_scored = [
                    (_dot(q_vec, v), sid) for (sid, _), v in zip(passages, doc_vecs)
                ]
                cos_scored.sort(key=lambda x: x[0], reverse=True)
                cos_ids = [sid for _, sid in cos_scored[:5]]
                cos_top1 = float(cos_scored[0][0]) if cos_scored else 0.0

                # RRF steelman
                rrf_map: Dict[str, float] = {}
                for rank, (sid, _) in enumerate(fts_rows[:25], start=1):
                    rrf_map[sid] = rrf_map.get(sid, 0.0) + 1.0 / (60 + rank)
                for rank, (_, sid) in enumerate(cos_scored[:25], start=1):
                    rrf_map[sid] = rrf_map.get(sid, 0.0) + 1.0 / (60 + rank)
                rrf_ranked = sorted(rrf_map.items(), key=lambda kv: kv[1], reverse=True)
                rrf_ids = [sid for sid, _ in rrf_ranked[:5]]
                rrf_top1 = float(rrf_ranked[0][1]) if rrf_ranked else 0.0

                # 2) Real MNemo encrypted single file (same vectors + hybrid recall!)
                m_path = tmpdir / f"lme_{qi}.mnemo"
                m_key = mnemo_engine.generate_key()
                mdb = mnemo_engine.open_with_key(str(m_path), m_key, dimensions=dims)
                for (sid, txt), vec in zip(passages, doc_vecs):
                    mdb.remember(
                        txt,
                        "episodic",
                        list(vec),
                        metadata={"lme_sid": sid},
                    )
                resp = mdb.recall(list(q_vec), top_k=5, track_access=False, keywords=question)
                mdb.close()
                m_path.unlink(missing_ok=True)
                hits = resp["hits"] if isinstance(resp, dict) else resp
                mnemo_ids = [str((h.get("metadata") or {}).get("lme_sid", "")) for h in hits]
                mnemo_top1 = float(hits[0].get("score", 0.0)) if hits else 0.0

                ranked_by_sys = {
                    "sqlite_fts5": (fts_ids, fts_top1),
                    "sqlite_cosine": (cos_ids, cos_top1),
                    "sqlite_fts5_cosine_rrf": (rrf_ids, rrf_top1),
                    "mnemo": (mnemo_ids, mnemo_top1),
                }

                for sys_name, (top5, top1_score) in ranked_by_sys.items():
                    if is_abs:
                        abs_top1[sys_name].append(top1_score)
                    else:
                        ans_top1[sys_name].append(top1_score)
                        found_rank: Optional[int] = None
                        for rank, sid in enumerate(top5, start=1):
                            if sid in answer_sids:
                                found_rank = rank
                                break
                        hit5 = found_rank is not None
                        rr = (1.0 / found_rank) if found_rank is not None else 0.0
                        _record(sys_name, qtype, hit5, rr)
                        _record(sys_name, "overall_answerable", hit5, rr)
                        if qtype.startswith("single-session"):
                            _record(sys_name, "single-session", hit5, rr)
    finally:
        if hasattr(embedder, "close"):
            embedder.close()

    elapsed_secs = round(time.perf_counter() - t0, 2)
    summarized: Dict[str, Any] = {}
    for sys_name in systems:
        cats_out: Dict[str, Any] = {}
        for cat, st in sorted(cat_stats[sys_name].items()):
            n = int(st["n"])
            cats_out[cat] = {
                "count": n,
                "r_at_5": round(st["r5"] / n, 4) if n else 0.0,
                "mrr": round(st["mrr"] / n, 4) if n else 0.0,
            }
        a_pos = ans_top1[sys_name]
        a_neg = abs_top1[sys_name]
        summarized[sys_name] = {
            "categories": cats_out,
            "abstention_separation": {
                "answerable_count": len(a_pos),
                "abstention_count": len(a_neg),
                "answerable_mean_top1": round(sum(a_pos) / len(a_pos), 4) if a_pos else 0.0,
                "abstention_mean_top1": round(sum(a_neg) / len(a_neg), 4) if a_neg else 0.0,
                "score_auroc": _auroc(a_pos, a_neg),
            },
        }

    return {
        "track": "B",
        "name": "LongMemEval-S (retrieval-only, zero API keys)",
        "dataset": {
            "source": "xiaowu0162/longmemeval-cleaned (MIT)",
            "filename": ds_path.name,
            "sha256": ds_sha256,
            "total_questions_in_file": total_available,
            "evaluated_questions": len(items),
            "stratified_sample": max_questions is not None and max_questions < total_available,
        },
        "seed": seed,
        "embedder": {
            "name": embedder.name,
            "dimensions": dims,
        },
        "elapsed_secs": elapsed_secs,
        "systems": summarized,
    }
