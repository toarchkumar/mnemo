"""Six fair local baselines and shared metrics for MNemo Track A benchmarks.

Baselines (all sharing identical embeddings for vector/hybrid methods):
  1. claude_md             - Flat CLAUDE.md markdown file (4KB / 8KB / 16KB budgets)
  2. markdown_ripgrep      - Plain-text notes/*.md folder + rg (or Python fallback)
  3. sqlite_fts5           - stdlib sqlite3 FTS5 (BM25 lexical search)
  4. sqlite_cosine         - stdlib sqlite3 + unencrypted float32 cosine scan
  5. sqlite_fts5_cosine_rrf - Local steelman: 20-line RRF over FTS5 + cosine
  6. mnemo                 - Encrypted AES-256-GCM single-file mnemo v0.26.0
"""

from __future__ import annotations

import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import sqlite3
import struct
import subprocess
import tempfile
import time
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Tuple

from .corpus import EvalQuery, MemoryRecord, TrackACorpus, TurnRecord

ARCTIC_QUERY_PREFIX = "Represent this sentence for searching relevant passages: "
_TOKEN_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:/-]*[A-Za-z0-9]|[A-Za-z0-9]+")
_STOPWORDS = frozenset(
    {
        "the",
        "and",
        "for",
        "with",
        "that",
        "this",
        "from",
        "into",
        "about",
        "what",
        "why",
        "when",
        "where",
        "how",
        "did",
        "does",
        "was",
        "were",
        "are",
        "have",
        "has",
        "not",
        "use",
        "using",
        "can",
        "our",
        "all",
        "any",
        "its",
        "you",
        "your",
        "way",
    }
)


def est_tokens(text: str) -> int:
    """Standard ~4 chars/token approximation for prompt budget reporting."""
    return max(1, (len(text.encode("utf-8")) + 3) // 4) if text else 0


def percentile(values: Sequence[float], pct: float) -> float:
    """Compute linear-interpolated percentile (0..100) without numpy."""
    if not values:
        return 0.0
    xs = sorted(values)
    if len(xs) == 1:
        return float(xs[0])
    pos = (pct / 100.0) * (len(xs) - 1)
    lo = int(math.floor(pos))
    hi = min(len(xs) - 1, lo + 1)
    frac = pos - lo
    return float(xs[lo] * (1.0 - frac) + xs[hi] * frac)


def _dot(a: Sequence[float], b: Sequence[float]) -> float:
    return sum(x * y for x, y in zip(a, b))


def _normalize(vec: Sequence[float]) -> List[float]:
    norm = math.sqrt(sum(x * x for x in vec))
    if norm <= 1e-12:
        out = [0.0] * len(vec)
        if out:
            out[0] = 1.0
        return out
    return [x / norm for x in vec]


def _extract_tokens(text: str) -> List[str]:
    """Extract lowercase tokens preserving identifiers plus split parts."""
    out: List[str] = []
    seen = set()
    for raw in _TOKEN_RE.findall(text):
        low = raw.lower()
        if len(low) >= 2 and low not in _STOPWORDS and low not in seen:
            seen.add(low)
            out.append(low)
        # Also index sub-parts of compound symbols so FTS/regex stay fair.
        for sub in re.split(r"[_.:/-]+", low):
            if len(sub) >= 3 and sub not in _STOPWORDS and sub not in seen:
                seen.add(sub)
                out.append(sub)
    return out


# ---------------------------------------------------------------------------
# Shared Embedders (same vectors fed to ALL vector/hybrid baselines!)
# ---------------------------------------------------------------------------


class DeterministicHashEmbedder:
    """Fast offline stdlib 64-dim embedder for CI `--smoke` (zero downloads)."""

    name = "deterministic-hash-64d"
    dimensions = 64

    def embed_documents(self, texts: Sequence[str]) -> List[List[float]]:
        return [self._embed_one(t) for t in texts]

    def embed_queries(self, texts: Sequence[str]) -> List[List[float]]:
        return [self._embed_one(t) for t in texts]

    def _embed_one(self, text: str) -> List[float]:
        vec = [0.0] * self.dimensions
        low = text.lower()
        tokens = _extract_tokens(low)
        for tok in tokens:
            h = hashlib.blake2b(tok.encode("utf-8"), digest_size=8).digest()
            idx = int.from_bytes(h[:4], "little") % self.dimensions
            sign = 1.0 if (h[4] & 1) == 0 else -1.0
            vec[idx] += sign * 2.0
            if len(tok) >= 4:
                for i in range(len(tok) - 2):
                    tri = tok[i : i + 3]
                    th = hashlib.blake2b(tri.encode("utf-8"), digest_size=8).digest()
                    tidx = int.from_bytes(th[:4], "little") % self.dimensions
                    tsign = 1.0 if (th[4] & 1) == 0 else -1.0
                    vec[tidx] += tsign * 0.5
        return _normalize(vec)


class BuiltinMnemoEmbedder:
    """Computes exact 384-dim Snowflake/snowflake-arctic-embed-xs vectors once
    via installed `mnemo_engine` built-in embedder (zero extra model download,
    zero API keys). Uses exact `ARCTIC_QUERY_PREFIX` on queries so SQLite+cosine,
    SQLite FTS5+cosine RRF, and mnemo share byte-identical 384-dim embeddings.
    """

    name = "Snowflake/snowflake-arctic-embed-xs"
    dimensions = 384

    def __init__(self) -> None:
        import mnemo_engine  # type: ignore

        info = mnemo_engine.builtin_embedder_info()
        if not info.get("available"):
            raise RuntimeError("mnemo_engine built without embed-candle support")
        if not info.get("installed"):
            mnemo_engine.install_builtin_embedder()
        self._mnemo_engine = mnemo_engine
        self._tmpdir = tempfile.TemporaryDirectory(prefix="mnemo-bench-emb-")
        self._key = mnemo_engine.generate_key()
        self._db = mnemo_engine.open_with_key(
            os.path.join(self._tmpdir.name, "embedder.mnemo"),
            self._key,
            dimensions=384,
        )
        self._db.use_builtin_embedder()
        self._cache: Dict[str, List[float]] = {}

    def _embed_raw(self, texts: Sequence[str]) -> List[List[float]]:
        out: List[List[float]] = []
        for t in texts:
            if t in self._cache:
                out.append(self._cache[t])
                continue
            mid = self._db.remember_text(t, "semantic")
            if isinstance(mid, dict):
                mid = mid["id"]
            rec = self._db.get(mid)
            vec = _normalize([float(x) for x in rec["vector"]])
            self._cache[t] = vec
            out.append(vec)
        return out

    def embed_documents(self, texts: Sequence[str]) -> List[List[float]]:
        return self._embed_raw(texts)

    def embed_queries(self, texts: Sequence[str]) -> List[List[float]]:
        prefixed = [f"{ARCTIC_QUERY_PREFIX}{t}" for t in texts]
        return self._embed_raw(prefixed)

    def close(self) -> None:
        try:
            self._db.close()
        except Exception:
            pass
        self._tmpdir.cleanup()


def make_embedder(smoke: bool) -> Any:
    if smoke:
        return DeterministicHashEmbedder()
    return BuiltinMnemoEmbedder()


# ---------------------------------------------------------------------------
# Baseline 1: Flat CLAUDE.md
# ---------------------------------------------------------------------------


class ClaudeMdBaseline:
    """Single flat CLAUDE.md file accumulating notes chronologically.

    Evaluated at 4KB / 8KB / 16KB prompt budgets (keeping the most-recent tail
    so recent updates stay in-window — the fairest possible flat-file policy).
    """

    name = "claude_md"

    def __init__(self, tmpdir: Path, records: Sequence[MemoryRecord]) -> None:
        self.path = tmpdir / "CLAUDE.md"
        lines: List[str] = ["# Project Memory (CLAUDE.md)\n"]
        self._entries: List[Tuple[str, str, str]] = []  # (doc_id, line, content)
        for r in records:
            ref_tag = f" [{' '.join(r.refs)}]" if r.refs else ""
            key_tag = f" ({r.key})" if r.key else ""
            line = f"- [{r.doc_id}]{key_tag}{ref_tag}: {r.content}\n"
            lines.append(line)
            self._entries.append((r.doc_id, line, r.content))
        self.full_text = "".join(lines)
        self.path.write_text(self.full_text, encoding="utf-8")
        self.disk_bytes = self.path.stat().st_size

    def _window_entries(self, budget_bytes: int) -> Tuple[List[Tuple[str, str, str]], int]:
        """Take the newest entries that fit in `budget_bytes`."""
        kept: List[Tuple[str, str, str]] = []
        used = 0
        for item in reversed(self._entries):
            b = len(item[1].encode("utf-8"))
            if used + b > budget_bytes:
                break
            kept.append(item)
            used += b
        kept.reverse()
        return kept, used

    def search_with_budget(
        self, query: str, budget_bytes: int = 8192, top_k: int = 5
    ) -> Tuple[List[str], int]:
        """Rank in-window CLAUDE.md entries by lexical overlap (simulating attention
        within the injected prompt window; returns (doc_ids, injected_bytes))."""
        window, used = self._window_entries(budget_bytes)
        q_toks = _extract_tokens(query)
        scored: List[Tuple[float, int, str]] = []
        for idx, (doc_id, line, _content) in enumerate(window):
            low = line.lower()
            hits = sum(1.0 for t in q_toks if t in low)
            # Even if 0 lexical hits, flat CLAUDE.md dumps the whole window into context!
            scored.append((hits, idx, doc_id))
        scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
        return [d for _, _, d in scored[:top_k]], used

    def search(self, query: str, top_k: int = 5) -> List[str]:
        ids, _ = self.search_with_budget(query, budget_bytes=8192, top_k=top_k)
        return ids

    def abstains(self, _q: EvalQuery) -> bool:
        # Flat CLAUDE.md dumps notes unconditionally; it has no [Unknown] abstention mechanism.
        return False

    def budget_stats(self, budgets: Sequence[int] = (4096, 8192, 16384)) -> Dict[str, Any]:
        out: Dict[str, Any] = {
            "full_bytes": self.disk_bytes,
            "full_est_tokens": est_tokens(self.full_text),
        }
        for b in budgets:
            window, used = self._window_entries(b)
            out[f"budget_{b // 1024}kb"] = {
                "injected_bytes": used,
                "injected_est_tokens": est_tokens("".join(x[1] for x in window)),
                "records_fitting": len(window),
                "total_records": len(self._entries),
            }
        return out


# ---------------------------------------------------------------------------
# Baseline 2: Plain-text Markdown Folder + ripgrep (or Python regex fallback)
# ---------------------------------------------------------------------------


class MarkdownRipgrepBaseline:
    """notes/*.md folder searched with `rg` when available, else Python regex."""

    name = "markdown_ripgrep"

    def __init__(self, tmpdir: Path, records: Sequence[MemoryRecord]) -> None:
        self.notes_dir = tmpdir / "notes"
        self.notes_dir.mkdir(parents=True, exist_ok=True)
        self._rg_bin = shutil.which("rg")
        self._files: Dict[str, Tuple[Path, str]] = {}
        total_bytes = 0
        for r in records:
            fname = f"{r.doc_id}.md"
            fpath = self.notes_dir / fname
            ref_line = f"refs: {', '.join(r.refs)}\n" if r.refs else ""
            key_line = f"key: {r.key}\n" if r.key else ""
            body = f"# {r.doc_id}\n{key_line}{ref_line}\n{r.content}\n"
            fpath.write_text(body, encoding="utf-8")
            total_bytes += fpath.stat().st_size
            self._files[r.doc_id] = (fpath, body)
        self.disk_bytes = total_bytes
        self.used_rg = self._rg_bin is not None

    def search(self, query: str, top_k: int = 5) -> List[str]:
        tokens = _extract_tokens(query)
        if not tokens:
            return []
        if self._rg_bin:
            return self._search_rg(tokens, top_k)
        return self._search_python(tokens, top_k)

    def _search_rg(self, tokens: Sequence[str], top_k: int) -> List[str]:
        pattern = "|".join(re.escape(t) for t in tokens[:12])
        proc = subprocess.run(
            [self._rg_bin, "-i", "-c", "-E", pattern, str(self.notes_dir)],  # type: ignore[list-item]
            text=True,
            capture_output=True,
        )
        if proc.returncode not in (0, 1):
            return self._search_python(tokens, top_k)
        scored: List[Tuple[int, str]] = []
        for line in proc.stdout.splitlines():
            if ":" not in line:
                continue
            path_part, cnt_part = line.rsplit(":", 1)
            try:
                cnt = int(cnt_part.strip())
            except ValueError:
                continue
            doc_id = Path(path_part).stem
            # Also count distinct token matches for fair ranking vs raw line count.
            body_low = self._files.get(doc_id, (None, ""))[1].lower()
            distinct = sum(1 for t in tokens if t in body_low)
            scored.append((distinct * 10 + cnt, doc_id))
        scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
        return [d for _, d in scored[:top_k]]

    def _search_python(self, tokens: Sequence[str], top_k: int) -> List[str]:
        scored: List[Tuple[int, str]] = []
        for doc_id, (_p, body) in self._files.items():
            low = body.lower()
            distinct = sum(1 for t in tokens if t in low)
            if distinct == 0:
                continue
            occ = sum(low.count(t) for t in tokens)
            scored.append((distinct * 10 + occ, doc_id))
        scored.sort(key=lambda x: (x[0], x[1]), reverse=True)
        return [d for _, d in scored[:top_k]]

    def abstains(self, q: EvalQuery) -> bool:
        target = q.target_ref or q.query
        if q.target_ref:
            # Check exact file ref grep first (the realistic developer `rg src/foo.rs notes/` flow).
            needle = q.target_ref.lower()
            for _doc_id, (_p, body) in self._files.items():
                if needle in body.lower():
                    return False
            return True
        return len(self.search(target, top_k=5)) == 0

    def bytes_for_ids(self, ids: Sequence[str], budget_bytes: int) -> int:
        used = 0
        for d in ids:
            if d in self._files:
                b = len(self._files[d][1].encode("utf-8"))
                if used + b <= budget_bytes:
                    used += b
        return used


# ---------------------------------------------------------------------------
# Baseline 3, 4, 5: SQLite FTS5, SQLite + Cosine, SQLite FTS5 + Cosine RRF
# ---------------------------------------------------------------------------


def _pack_f32(vec: Sequence[float]) -> bytes:
    return struct.pack(f"<{len(vec)}f", *vec)


def _unpack_f32(blob: bytes, dims: int) -> Tuple[float, ...]:
    return struct.unpack(f"<{dims}f", blob)


def _fts5_match_expr(query: str) -> str:
    """Build a safe OR FTS5 query preserving exact identifiers (quoted)."""
    toks = _extract_tokens(query)
    if not toks:
        return ""
    quoted = ['"' + t.replace('"', '""') + '"' for t in toks[:16]]
    return " OR ".join(quoted)


class SqliteLocalBaselines:
    """Provides three unencrypted stdlib sqlite3 baselines over identical data:
      - sqlite_fts5            (lexical BM25 only)
      - sqlite_cosine          (float32 vector cosine only)
      - sqlite_fts5_cosine_rrf (local hybrid steelman: RRF over FTS5 + cosine)
    """

    def __init__(
        self,
        tmpdir: Path,
        records: Sequence[MemoryRecord],
        doc_vectors: Sequence[Sequence[float]],
    ) -> None:
        self.dims = len(doc_vectors[0]) if doc_vectors else 64
        self.fts_path = tmpdir / "sqlite_fts5.db"
        self.vec_path = tmpdir / "sqlite_cosine.db"
        self.rrf_path = tmpdir / "sqlite_rrf.db"

        self._content_by_id: Dict[str, str] = {}
        self._vectors: List[Tuple[str, Tuple[float, ...]]] = []

        # 1) FTS5-only DB (for honest disk size measurement)
        self.fts_conn = sqlite3.connect(str(self.fts_path))
        self.fts_conn.execute(
            "CREATE TABLE docs (doc_id TEXT PRIMARY KEY, key_name TEXT, refs TEXT, content TEXT)"
        )
        self.fts_conn.execute(
            "CREATE VIRTUAL TABLE docs_fts USING fts5(doc_id UNINDEXED, content, refs, key_name)"
        )

        # 2) Vector-only DB (for honest float32 disk size measurement)
        self.vec_conn = sqlite3.connect(str(self.vec_path))
        self.vec_conn.execute(
            "CREATE TABLE docs (doc_id TEXT PRIMARY KEY, key_name TEXT, refs TEXT, content TEXT, vec BLOB)"
        )

        # 3) Hybrid RRF DB (FTS5 + float32 vectors together)
        self.rrf_conn = sqlite3.connect(str(self.rrf_path))
        self.rrf_conn.execute(
            "CREATE TABLE docs (doc_id TEXT PRIMARY KEY, key_name TEXT, refs TEXT, content TEXT, vec BLOB)"
        )
        self.rrf_conn.execute(
            "CREATE VIRTUAL TABLE docs_fts USING fts5(doc_id UNINDEXED, content, refs, key_name)"
        )

        for rec, vec in zip(records, doc_vectors):
            refs_s = " ".join(rec.refs)
            key_s = rec.key or ""
            blob = _pack_f32(vec)
            self._content_by_id[rec.doc_id] = rec.content
            self._vectors.append((rec.doc_id, tuple(vec)))

            self.fts_conn.execute(
                "INSERT INTO docs VALUES (?, ?, ?, ?)",
                (rec.doc_id, key_s, refs_s, rec.content),
            )
            self.fts_conn.execute(
                "INSERT INTO docs_fts VALUES (?, ?, ?, ?)",
                (rec.doc_id, rec.content, refs_s, key_s),
            )
            self.vec_conn.execute(
                "INSERT INTO docs VALUES (?, ?, ?, ?, ?)",
                (rec.doc_id, key_s, refs_s, rec.content, blob),
            )
            self.rrf_conn.execute(
                "INSERT INTO docs VALUES (?, ?, ?, ?, ?)",
                (rec.doc_id, key_s, refs_s, rec.content, blob),
            )
            self.rrf_conn.execute(
                "INSERT INTO docs_fts VALUES (?, ?, ?, ?)",
                (rec.doc_id, rec.content, refs_s, key_s),
            )

        self.fts_conn.commit()
        self.vec_conn.commit()
        self.rrf_conn.commit()

        self.fts_disk_bytes = self.fts_path.stat().st_size
        self.vec_disk_bytes = self.vec_path.stat().st_size
        self.rrf_disk_bytes = self.rrf_path.stat().st_size

    def search_fts5(self, query: str, top_k: int = 5) -> List[str]:
        expr = _fts5_match_expr(query)
        if not expr:
            return []
        try:
            rows = self.fts_conn.execute(
                "SELECT doc_id FROM docs_fts WHERE docs_fts MATCH ? ORDER BY bm25(docs_fts) LIMIT ?",
                (expr, top_k),
            ).fetchall()
            return [r[0] for r in rows]
        except sqlite3.OperationalError:
            return []

    def search_cosine(self, q_vec: Sequence[float], top_k: int = 5) -> List[str]:
        scored = [(_dot(q_vec, v), doc_id) for doc_id, v in self._vectors]
        scored.sort(key=lambda x: x[0], reverse=True)
        return [d for _, d in scored[:top_k]]

    def search_rrf(
        self, query: str, q_vec: Sequence[float], top_k: int = 5, rrf_k: int = 60
    ) -> List[str]:
        """Fair 20-line local steelman: Reciprocal Rank Fusion over FTS5 + cosine."""
        fts_hits = self.search_fts5(query, top_k=25)
        cos_hits = self.search_cosine(q_vec, top_k=25)
        scores: Dict[str, float] = {}
        for rank, doc_id in enumerate(fts_hits, start=1):
            scores[doc_id] = scores.get(doc_id, 0.0) + 1.0 / (rrf_k + rank)
        for rank, doc_id in enumerate(cos_hits, start=1):
            scores[doc_id] = scores.get(doc_id, 0.0) + 1.0 / (rrf_k + rank)
        ranked = sorted(scores.items(), key=lambda kv: kv[1], reverse=True)
        return [d for d, _ in ranked[:top_k]]

    def abstains_fts5(self, q: EvalQuery) -> bool:
        target = q.target_ref or q.query
        if q.target_ref:
            expr = '"' + q.target_ref.replace('"', '""') + '"'
            try:
                rows = self.fts_conn.execute(
                    "SELECT doc_id FROM docs_fts WHERE docs_fts MATCH ? LIMIT 1",
                    (expr,),
                ).fetchall()
                return len(rows) == 0
            except sqlite3.OperationalError:
                return True
        return len(self.search_fts5(target, top_k=5)) == 0

    def bytes_for_ids(self, ids: Sequence[str], budget_bytes: int) -> int:
        used = 0
        for d in ids:
            c = self._content_by_id.get(d, "")
            b = len(c.encode("utf-8"))
            if used + b <= budget_bytes:
                used += b
        return used

    def close(self) -> None:
        self.fts_conn.close()
        self.vec_conn.close()
        self.rrf_conn.close()


# ---------------------------------------------------------------------------
# Baseline 6: Real MNemo v0.26.0 (encrypted single-file engine + CLI)
# ---------------------------------------------------------------------------


def _find_mnemo_bin(explicit: Optional[str] = None) -> str:
    if explicit:
        p = Path(explicit)
        if p.exists():
            return str(p.resolve())
        raise FileNotFoundError(f"--mnemo-bin not found: {explicit}")
    candidates = [
        Path.home() / ".local/bin/mnemo",
        Path("mnemo/target/release/mnemo"),
        Path("mnemo/target/debug/mnemo"),
    ]
    for c in candidates:
        if c.exists() and os.access(c, os.X_OK):
            return str(c.resolve())
    found = shutil.which("mnemo")
    if found:
        return found
    raise FileNotFoundError("Could not find `mnemo` binary; pass --mnemo-bin <path>")


class MnemoBaseline:
    """Evaluates real encrypted MNemo v0.26.0:
      - Keyed supersession (`key=...`), hybrid recall (`recall_text` / `recall`)
      - `mnemo confirm --from-commit` + `mnemo why` strict `[Unknown]` abstention
      - `mnemo compact` marker-turn folding savings
      - Warm handle p50/p95 ms + cold CLI breakdown + PreToolUse no-op vs hit p50/p95 ms
    """

    name = "mnemo"

    def __init__(
        self,
        tmpdir: Path,
        corpus: TrackACorpus,
        doc_vectors: Sequence[Sequence[float]],
        mnemo_bin: str,
        use_builtin: bool,
    ) -> None:
        import mnemo_engine  # type: ignore

        self._mnemo_engine = mnemo_engine
        self.mnemo_bin = mnemo_bin
        self.use_builtin = use_builtin
        self.dims = len(doc_vectors[0]) if doc_vectors else 64

        # Set up a real git repo in tmpdir so `mnemo why`, `confirm --from-commit`,
        # and `mnemo hook pre-tool-use` exercise exact production code paths.
        self.repo_dir = tmpdir / "mnemo_repo"
        self.repo_dir.mkdir(parents=True, exist_ok=True)
        for rel in corpus.repo_files:
            fp = self.repo_dir / rel
            fp.parent.mkdir(parents=True, exist_ok=True)
            fp.write_text(f"// benchmark placeholder for {rel}\n", encoding="utf-8")

        git_env = os.environ.copy()
        git_env.update(
            {
                "GIT_AUTHOR_NAME": "Bench",
                "GIT_AUTHOR_EMAIL": "bench@example.com",
                "GIT_COMMITTER_NAME": "Bench",
                "GIT_COMMITTER_EMAIL": "bench@example.com",
            }
        )
        subprocess.run(["git", "init", "-q"], cwd=self.repo_dir, env=git_env, check=True)
        subprocess.run(["git", "add", "."], cwd=self.repo_dir, env=git_env, check=True)
        subprocess.run(
            ["git", "commit", "-q", "-m", "init benchmark repo"],
            cwd=self.repo_dir,
            env=git_env,
            check=True,
        )

        self.brain_path = self.repo_dir / ".git/mnemo/project.mnemo"
        self.brain_path.parent.mkdir(parents=True, exist_ok=True)
        self.key_bytes = mnemo_engine.generate_key()
        self.key_file = tmpdir / "bench.key"
        self.key_file.write_bytes(self.key_bytes)
        os.chmod(self.key_file, 0o600)

        self.cli_env = os.environ.copy()
        self.cli_env["MNEMO_DEV_NO_KEYCHAIN"] = "1"
        self.cli_env["MNEMO_KEY_FILE"] = str(self.key_file)
        self.cli_env.pop("MNEMO_PASSPHRASE", None)
        self.cli_env.pop("MNEMO_KEY", None)

        # Build the encrypted single-file brain via mnemo_engine.
        db = mnemo_engine.open_with_key(
            str(self.brain_path), self.key_bytes, dimensions=self.dims
        )
        if use_builtin:
            db.use_builtin_embedder()

        self._ulid_to_doc_id: Dict[str, str] = {}
        self._doc_id_to_ulid: Dict[str, str] = {}
        self._content_by_id: Dict[str, str] = {}
        confirm_targets: List[str] = []

        for rec, vec in zip(corpus.records, doc_vectors):
            meta: Dict[str, Any] = {"bench_doc_id": rec.doc_id, "subsystem": rec.subsystem}
            if rec.refs:
                meta["_mnemo.refs"] = list(rec.refs)
            if rec.epistemic == "hypothesis":
                meta["_mnemo.epistemic"] = "hypothesis"
            self._content_by_id[rec.doc_id] = rec.content

            res = db.remember(
                rec.content,
                rec.memory_type,
                list(vec),
                metadata=meta,
                key=rec.key,
            )
            ulid = res["id"] if isinstance(res, dict) else str(res)
            self._ulid_to_doc_id[ulid] = rec.doc_id
            self._doc_id_to_ulid[rec.doc_id] = ulid
            if rec.confirmed and not rec.is_superseded:
                confirm_targets.append(ulid)

        db.flush()
        db.close()

        # Batch-confirm all confirmed [Fact] records atomically via a single commit
        # with `Mnemo-Ref:` trailers (exercises v0.26.0 `confirm --from-commit`!).
        if confirm_targets:
            trailers = "\n".join(f"Mnemo-Ref: {u}" for u in confirm_targets)
            commit_msg = f"chore(bench): confirm ground-truth facts\n\n{trailers}"
            subprocess.run(
                ["git", "commit", "--allow-empty", "-q", "-m", commit_msg],
                cwd=self.repo_dir,
                env=git_env,
                check=True,
            )
            sha = subprocess.check_output(
                ["git", "rev-parse", "HEAD"], cwd=self.repo_dir, text=True
            ).strip()
            proc = subprocess.run(
                [self.mnemo_bin, "confirm", str(self.brain_path), "--from-commit", sha],
                cwd=self.repo_dir,
                env=self.cli_env,
                text=True,
                capture_output=True,
            )
            if proc.returncode != 0:
                raise RuntimeError(
                    f"mnemo confirm --from-commit failed ({proc.returncode}): {proc.stderr}"
                )

        # Compact once before measuring clean facts-only encrypted disk footprint!
        mnemo_engine.compact_file_with_key(str(self.brain_path), self.key_bytes)
        self.disk_bytes = self.brain_path.stat().st_size

        # Open warm read-only handle for recall & warm latency measurements so
        # concurrent CLI read commands (`why`, `pre-tool-use`, `recall`) never collide.
        self._db = mnemo_engine.open_with_key(
            str(self.brain_path), self.key_bytes, dimensions=self.dims, read_only=True
        )
        if use_builtin:
            self._db.use_builtin_embedder()

    def search(
        self,
        query: str,
        q_vec: Sequence[float],
        top_k: int = 5,
        max_bytes: Optional[int] = None,
    ) -> Tuple[List[str], int]:
        kwargs: Dict[str, Any] = {"top_k": top_k, "track_access": False}
        if max_bytes is not None:
            kwargs["max_bytes"] = max_bytes
        if self.use_builtin:
            resp = self._db.recall_text(query, **kwargs)
        else:
            resp = self._db.recall(list(q_vec), keywords=query, **kwargs)
        hits = resp["hits"] if isinstance(resp, dict) else resp
        ids: List[str] = []
        used_bytes = 0
        for h in hits:
            uid = h.get("id", "")
            meta = h.get("metadata") or {}
            doc_id = meta.get("bench_doc_id") or self._ulid_to_doc_id.get(uid, uid)
            ids.append(doc_id)
            used_bytes += len(str(h.get("content", "")).encode("utf-8"))
        return ids, used_bytes

    def why_abstains(self, q: EvalQuery) -> bool:
        """Run real `mnemo why <target> --format json` and check strict [Unknown]."""
        target = q.target_ref or q.query
        proc = subprocess.run(
            [self.mnemo_bin, "why", target, "--format", "json"],
            cwd=self.repo_dir,
            env=self.cli_env,
            text=True,
            capture_output=True,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"mnemo why {target!r} failed: {proc.stderr}")
        data = json.loads(proc.stdout)
        return data.get("status") != "known"

    def measure_warm_latency(
        self,
        queries: Sequence[Tuple[str, Sequence[float]]],
        iterations: int = 100,
    ) -> Dict[str, float]:
        """Measure warm in-process handle recall latency (p50 / p95 ms)."""
        # Warm-up 5 queries first.
        for q, v in queries[:5]:
            self.search(q, v, top_k=5)
        vec_ms: List[float] = []
        e2e_ms: List[float] = []
        n = len(queries)
        for i in range(iterations):
            q, v = queries[i % n]
            t0 = time.perf_counter()
            self._db.recall(list(v), top_k=5, track_access=False, keywords=q)
            vec_ms.append((time.perf_counter() - t0) * 1000.0)
            if self.use_builtin and i < min(iterations, 40):
                t1 = time.perf_counter()
                self._db.recall_text(q, top_k=5, track_access=False)
                e2e_ms.append((time.perf_counter() - t1) * 1000.0)
        out = {
            "warm_handle_preembedded_p50_ms": round(percentile(vec_ms, 50), 3),
            "warm_handle_preembedded_p95_ms": round(percentile(vec_ms, 95), 3),
        }
        if e2e_ms:
            out["warm_handle_with_embed_p50_ms"] = round(percentile(e2e_ms, 50), 3)
            out["warm_handle_with_embed_p95_ms"] = round(percentile(e2e_ms, 95), 3)
        return out

    def measure_cold_cli_breakdown(
        self, tmpdir: Path, sample_query: str, runs: int = 7
    ) -> Dict[str, Any]:
        """Transparent end-to-end cold CLI wall-clock breakdown (REV-032.1):
        process spawn (--version), cold CLI recall with raw key (Keychain-equiv),
        and cold CLI recall with Argon2id passphrase."""
        ver_ms: List[float] = []
        for _ in range(runs):
            t0 = time.perf_counter()
            subprocess.run([self.mnemo_bin, "--version"], capture_output=True, check=True)
            ver_ms.append((time.perf_counter() - t0) * 1000.0)

        key_cli_ms: List[float] = []
        if self.use_builtin:
            for _ in range(runs):
                t0 = time.perf_counter()
                proc = subprocess.run(
                    [
                        self.mnemo_bin,
                        "recall",
                        str(self.brain_path),
                        "--text",
                        sample_query,
                        "--no-track",
                    ],
                    cwd=self.repo_dir,
                    env=self.cli_env,
                    capture_output=True,
                )
                if proc.returncode == 0:
                    key_cli_ms.append((time.perf_counter() - t0) * 1000.0)

        # Also time a passphrase-protected copy (Argon2id KDF cost transparency).
        pw_cli_ms: List[float] = []
        if self.use_builtin:
            pw_brain = tmpdir / "pw_cold.mnemo"
            shutil.copy2(self.brain_path, pw_brain)
            pw_env = self.cli_env.copy()
            pw_env["MNEMO_PASSPHRASE"] = "bench-passphrase-cold-kdf"
            rekey = subprocess.run(
                [self.mnemo_bin, "rekey", str(pw_brain), "--new-passphrase", "bench-passphrase-cold-kdf"],
                env=self.cli_env,
                capture_output=True,
                text=True,
            )
            if rekey.returncode == 0:
                pw_only_env = os.environ.copy()
                pw_only_env["MNEMO_DEV_NO_KEYCHAIN"] = "1"
                pw_only_env["MNEMO_PASSPHRASE"] = "bench-passphrase-cold-kdf"
                for _ in range(min(runs, 5)):
                    t0 = time.perf_counter()
                    proc = subprocess.run(
                        [
                            self.mnemo_bin,
                            "recall",
                            str(pw_brain),
                            "--text",
                            sample_query,
                            "--no-track",
                        ],
                        cwd=self.repo_dir,
                        env=pw_only_env,
                        capture_output=True,
                    )
                    if proc.returncode == 0:
                        pw_cli_ms.append((time.perf_counter() - t0) * 1000.0)

        out: Dict[str, Any] = {
            "cli_process_spawn_p50_ms": round(percentile(ver_ms, 50), 2),
            "cli_process_spawn_p95_ms": round(percentile(ver_ms, 95), 2),
        }
        if key_cli_ms:
            out["cold_cli_recall_raw_key_p50_ms"] = round(percentile(key_cli_ms, 50), 2)
            out["cold_cli_recall_raw_key_p95_ms"] = round(percentile(key_cli_ms, 95), 2)
        if pw_cli_ms:
            out["cold_cli_recall_passphrase_kdf_p50_ms"] = round(percentile(pw_cli_ms, 50), 2)
            out["cold_cli_recall_passphrase_kdf_p95_ms"] = round(percentile(pw_cli_ms, 95), 2)
        return out

    def measure_pretool_use_latency(
        self, anchored_rel: str, unanchored_rel: str, runs: int = 25
    ) -> Dict[str, Any]:
        """Measure PreToolUse anchored guardrail hit vs unanchored fast no-op p50/p95 ms."""
        hit_payload = json.dumps(
            {
                "cwd": str(self.repo_dir),
                "tool_name": "Edit",
                "tool_input": {"file_path": str(self.repo_dir / anchored_rel)},
            }
        )
        miss_payload = json.dumps(
            {
                "cwd": str(self.repo_dir),
                "tool_name": "Edit",
                "tool_input": {"file_path": str(self.repo_dir / unanchored_rel)},
            }
        )
        # Warm sidecar Bloom filter once via an anchored hit.
        warm = subprocess.run(
            [self.mnemo_bin, "hook", "pre-tool-use", "--client", "claude-code"],
            cwd=self.repo_dir,
            env=self.cli_env,
            input=hit_payload,
            text=True,
            capture_output=True,
            check=True,
        )
        if "[GUARDRAIL]" not in warm.stdout:
            raise RuntimeError(f"Expected [GUARDRAIL] on anchored file {anchored_rel}, got: {warm.stdout!r}")
        hit_bytes = len(warm.stdout.encode("utf-8"))

        noop_ms: List[float] = []
        for _ in range(runs):
            t0 = time.perf_counter()
            p = subprocess.run(
                [self.mnemo_bin, "hook", "pre-tool-use", "--client", "claude-code"],
                cwd=self.repo_dir,
                env=self.cli_env,
                input=miss_payload,
                text=True,
                capture_output=True,
                check=True,
            )
            noop_ms.append((time.perf_counter() - t0) * 1000.0)
            if p.stdout.strip():
                raise RuntimeError(f"Expected silent no-op for {unanchored_rel}, got: {p.stdout!r}")

        hit_ms: List[float] = []
        for _ in range(min(runs, 15)):
            t0 = time.perf_counter()
            p = subprocess.run(
                [self.mnemo_bin, "hook", "pre-tool-use", "--client", "claude-code"],
                cwd=self.repo_dir,
                env=self.cli_env,
                input=hit_payload,
                text=True,
                capture_output=True,
                check=True,
            )
            hit_ms.append((time.perf_counter() - t0) * 1000.0)
            if "[GUARDRAIL]" not in p.stdout:
                raise RuntimeError(f"Guardrail vanished on {anchored_rel}")

        return {
            "unanchored_noop_p50_ms": round(percentile(noop_ms, 50), 2),
            "unanchored_noop_p95_ms": round(percentile(noop_ms, 95), 2),
            "anchored_hit_p50_ms": round(percentile(hit_ms, 50), 2),
            "anchored_hit_p95_ms": round(percentile(hit_ms, 95), 2),
            "guardrail_payload_bytes": hit_bytes,
            "runs": runs,
        }

    def measure_compact_turn_folding(
        self, tmpdir: Path, turns: Sequence[TurnRecord], embedder: Any
    ) -> Dict[str, Any]:
        """Measure `mnemo compact` marker-turn folding savings on incrementally
        saved session turns (matching real Stop/SessionStart hook ingestion)."""
        turn_brain = tmpdir / "turns_compact.mnemo"
        key = self._mnemo_engine.generate_key()
        db = self._mnemo_engine.open_with_key(str(turn_brain), key, dimensions=self.dims)
        if self.use_builtin:
            db.use_builtin_embedder()
        else:
            db.set_embedder(
                lambda texts: [list(v) for v in embedder.embed_documents(texts)],
                name=embedder.name,
                dimensions=self.dims,
            )

        # Ingest turns incrementally (1 turn per hook call) so consecutive
        # marker-only turns arrive across separate writes, then fold via compact.
        base_ts = 1_760_000_000
        for idx, t in enumerate(turns):
            db.ingest_thread(
                t.thread_id,
                [
                    {
                        "turn_id": t.turn_id,
                        "role": t.role,
                        "content": t.content,
                        "timestamp": base_ts + idx,
                    }
                ],
            )
        db.flush()
        db.close()

        bytes_before = turn_brain.stat().st_size
        report = self._mnemo_engine.compact_file_with_key(str(turn_brain), key)
        bytes_after = turn_brain.stat().st_size
        savings_pct = (
            (1.0 - (bytes_after / bytes_before)) * 100.0 if bytes_before > 0 else 0.0
        )
        rep_dict = (
            {k: v for k, v in report.items() if isinstance(v, (int, float, bool, str))}
            if isinstance(report, dict)
            else {}
        )
        rec_before = int(rep_dict.get("before", len(turns)))
        rec_after = int(rep_dict.get("after", len(turns)))
        rec_reduction_pct = (
            ((rec_before - rec_after) / rec_before) * 100.0 if rec_before > 0 else 0.0
        )
        return {
            "total_turns": len(turns),
            "marker_only_turns": sum(1 for t in turns if t.is_marker),
            "records_before_compact": rec_before,
            "records_after_compact": rec_after,
            "folded_marker_turns": int(rep_dict.get("folded_marker_turns", 0)),
            "record_reduction_pct": round(rec_reduction_pct, 2),
            "bytes_before_compact": bytes_before,
            "bytes_after_compact": bytes_after,
            "disk_savings_pct": round(savings_pct, 2),
            "compact_report": rep_dict,
        }

    def close(self) -> None:
        try:
            self._db.close()
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Scoring Helpers (Anti-Gaming Paired Metrics per REV-032.2)
# ---------------------------------------------------------------------------


def score_ranking(
    queries: Sequence[EvalQuery],
    search_fn: Callable[[EvalQuery], Sequence[str]],
) -> Dict[str, float]:
    """Compute Recall@1, Recall@5, MRR, and Stale-Leak Rate over a query slice."""
    if not queries:
        return {"r_at_1": 0.0, "r_at_5": 0.0, "mrr": 0.0, "stale_leak_rate": 0.0, "count": 0}
    r1 = 0
    r5 = 0
    mrr_sum = 0.0
    stale_slots = 0
    total_slots = 0
    for q in queries:
        rel = set(q.relevant_ids)
        stale = set(q.stale_ids)
        hits = list(search_fn(q))[:5]
        if hits and hits[0] in rel:
            r1 += 1
        found_rank: Optional[int] = None
        for idx, doc_id in enumerate(hits, start=1):
            if doc_id in rel:
                found_rank = idx
                break
        if found_rank is not None:
            r5 += 1
            mrr_sum += 1.0 / found_rank
        if stale:
            # Stale-Leak Rate: % of top-5 returned entries that are superseded versions.
            stale_slots += sum(1 for doc_id in hits if doc_id in stale)
            total_slots += max(1, len(hits))
    n = len(queries)
    return {
        "r_at_1": round(r1 / n, 4),
        "r_at_5": round(r5 / n, 4),
        "mrr": round(mrr_sum / n, 4),
        "stale_leak_rate": round((stale_slots / total_slots) if total_slots else 0.0, 4),
        "count": n,
    }


def score_abstention(
    queries: Sequence[EvalQuery],
    abstains_fn: Callable[[EvalQuery], bool],
) -> Dict[str, float]:
    """Compute paired [Unknown] Abstention Rate and False-Abstention Rate."""
    neg = [q for q in queries if q.is_abstention_target]
    pos = [q for q in queries if q.is_anchored_target]
    neg_abstained = sum(1 for q in neg if abstains_fn(q))
    pos_abstained = sum(1 for q in pos if abstains_fn(q))
    return {
        "unknown_abstention_rate": round(neg_abstained / len(neg), 4) if neg else 0.0,
        "false_abstention_rate": round(pos_abstained / len(pos), 4) if pos else 0.0,
        "unanchored_count": len(neg),
        "anchored_count": len(pos),
    }


# ---------------------------------------------------------------------------
# Full Track A Evaluator
# ---------------------------------------------------------------------------


def run_track_a(
    corpus: TrackACorpus,
    smoke: bool = False,
    mnemo_bin: Optional[str] = None,
) -> Dict[str, Any]:
    """Run all 6 Track A baselines and collect paired quality, budget, compact,
    disk, and latency metrics."""
    bin_path = _find_mnemo_bin(mnemo_bin)
    embedder = make_embedder(smoke=smoke)
    try:
        doc_texts = [r.content for r in corpus.records]
        query_texts = [q.query for q in corpus.queries]
        t_emb0 = time.perf_counter()
        doc_vecs = embedder.embed_documents(doc_texts)
        query_vecs = embedder.embed_queries(query_texts)
        embed_secs = round(time.perf_counter() - t_emb0, 3)
        qvec_by_id = {q.query_id: v for q, v in zip(corpus.queries, query_vecs)}

        by_slice: Dict[str, List[EvalQuery]] = {}
        for q in corpus.queries:
            by_slice.setdefault(q.slice_name, []).append(q)

        with tempfile.TemporaryDirectory(prefix="mnemo-bench-tracka-") as td:
            tmpdir = Path(td)

            # Build all 6 baselines over the EXACT SAME records & embeddings.
            b_claude = ClaudeMdBaseline(tmpdir, corpus.records)
            b_rg = MarkdownRipgrepBaseline(tmpdir, corpus.records)
            b_sql = SqliteLocalBaselines(tmpdir, corpus.records, doc_vecs)
            b_mnemo = MnemoBaseline(
                tmpdir,
                corpus,
                doc_vecs,
                mnemo_bin=bin_path,
                use_builtin=not smoke,
            )

            try:
                results: Dict[str, Any] = {}

                # 1. CLAUDE.md
                claude_budgets = b_claude.budget_stats()
                claude_slice_scores: Dict[str, Any] = {}
                for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession"):
                    claude_slice_scores[sname] = score_ranking(
                        by_slice.get(sname, []),
                        lambda q: b_claude.search(q.query, top_k=5),
                    )
                claude_slice_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), b_claude.abstains
                )
                # Also score Latest-Truth@1 at 4KB / 8KB / 16KB budgets.
                claude_budget_quality = {}
                for kb in (4, 8, 16):
                    claude_budget_quality[f"budget_{kb}kb_sem_r5"] = score_ranking(
                        by_slice.get("semantic_paraphrase", []),
                        lambda q, b=kb * 1024: b_claude.search_with_budget(q.query, b, 5)[0],
                    )["r_at_5"]
                results["claude_md"] = {
                    "encrypted": False,
                    "disk_bytes": b_claude.disk_bytes,
                    "bytes_per_record": round(b_claude.disk_bytes / len(corpus.records), 1),
                    "context_budgets": claude_budgets,
                    "budget_quality": claude_budget_quality,
                    "slices": claude_slice_scores,
                }

                # 2. markdown_ripgrep
                rg_scores = {
                    sname: score_ranking(
                        by_slice.get(sname, []), lambda q: b_rg.search(q.query, top_k=5)
                    )
                    for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession")
                }
                rg_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), b_rg.abstains
                )
                rg_avg_bytes = sum(
                    b_rg.bytes_for_ids(b_rg.search(q.query, 5), 8192)
                    for q in by_slice.get("semantic_paraphrase", [])
                ) / max(1, len(by_slice.get("semantic_paraphrase", [])))
                results["markdown_ripgrep"] = {
                    "encrypted": False,
                    "used_rg_binary": b_rg.used_rg,
                    "disk_bytes": b_rg.disk_bytes,
                    "bytes_per_record": round(b_rg.disk_bytes / len(corpus.records), 1),
                    "avg_injected_bytes_at_8kb": round(rg_avg_bytes, 1),
                    "avg_injected_est_tokens_at_8kb": round(rg_avg_bytes / 4.0, 1),
                    "slices": rg_scores,
                }

                # 3. sqlite_fts5
                fts_scores = {
                    sname: score_ranking(
                        by_slice.get(sname, []),
                        lambda q: b_sql.search_fts5(q.query, top_k=5),
                    )
                    for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession")
                }
                fts_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), b_sql.abstains_fts5
                )
                fts_avg_bytes = sum(
                    b_sql.bytes_for_ids(b_sql.search_fts5(q.query, 5), 8192)
                    for q in by_slice.get("semantic_paraphrase", [])
                ) / max(1, len(by_slice.get("semantic_paraphrase", [])))
                results["sqlite_fts5"] = {
                    "encrypted": False,
                    "disk_bytes": b_sql.fts_disk_bytes,
                    "bytes_per_record": round(b_sql.fts_disk_bytes / len(corpus.records), 1),
                    "avg_injected_bytes_at_8kb": round(fts_avg_bytes, 1),
                    "avg_injected_est_tokens_at_8kb": round(fts_avg_bytes / 4.0, 1),
                    "slices": fts_scores,
                }

                # 4. sqlite_cosine
                cos_scores = {
                    sname: score_ranking(
                        by_slice.get(sname, []),
                        lambda q: b_sql.search_cosine(qvec_by_id[q.query_id], top_k=5),
                    )
                    for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession")
                }
                cos_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), lambda _q: False
                )
                cos_avg_bytes = sum(
                    b_sql.bytes_for_ids(b_sql.search_cosine(qvec_by_id[q.query_id], 5), 8192)
                    for q in by_slice.get("semantic_paraphrase", [])
                ) / max(1, len(by_slice.get("semantic_paraphrase", [])))
                results["sqlite_cosine"] = {
                    "encrypted": False,
                    "disk_bytes": b_sql.vec_disk_bytes,
                    "bytes_per_record": round(b_sql.vec_disk_bytes / len(corpus.records), 1),
                    "avg_injected_bytes_at_8kb": round(cos_avg_bytes, 1),
                    "avg_injected_est_tokens_at_8kb": round(cos_avg_bytes / 4.0, 1),
                    "slices": cos_scores,
                }

                # 5. sqlite_fts5_cosine_rrf (Local Steelman, REV-032.1)
                rrf_scores = {
                    sname: score_ranking(
                        by_slice.get(sname, []),
                        lambda q: b_sql.search_rrf(q.query, qvec_by_id[q.query_id], top_k=5),
                    )
                    for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession")
                }
                rrf_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), lambda _q: False
                )
                rrf_avg_bytes = sum(
                    b_sql.bytes_for_ids(
                        b_sql.search_rrf(q.query, qvec_by_id[q.query_id], 5), 8192
                    )
                    for q in by_slice.get("semantic_paraphrase", [])
                ) / max(1, len(by_slice.get("semantic_paraphrase", [])))
                results["sqlite_fts5_cosine_rrf"] = {
                    "encrypted": False,
                    "disk_bytes": b_sql.rrf_disk_bytes,
                    "bytes_per_record": round(b_sql.rrf_disk_bytes / len(corpus.records), 1),
                    "avg_injected_bytes_at_8kb": round(rrf_avg_bytes, 1),
                    "avg_injected_est_tokens_at_8kb": round(rrf_avg_bytes / 4.0, 1),
                    "slices": rrf_scores,
                }

                # 6. mnemo v0.26.0
                mnemo_scores = {
                    sname: score_ranking(
                        by_slice.get(sname, []),
                        lambda q: b_mnemo.search(q.query, qvec_by_id[q.query_id], top_k=5)[0],
                    )
                    for sname in ("semantic_paraphrase", "exact_identifier", "decision_supersession")
                }
                mnemo_scores["abstention"] = score_abstention(
                    by_slice.get("abstention", []), b_mnemo.why_abstains
                )

                # Context budget injections at 4KB / 8KB / 16KB
                mnemo_budgets: Dict[str, Any] = {}
                sem_qs = by_slice.get("semantic_paraphrase", [])
                for kb in (4, 8, 16):
                    used_list = [
                        b_mnemo.search(q.query, qvec_by_id[q.query_id], top_k=5, max_bytes=kb * 1024)[1]
                        for q in sem_qs
                    ]
                    avg_b = sum(used_list) / max(1, len(used_list))
                    mnemo_budgets[f"budget_{kb}kb"] = {
                        "avg_injected_bytes": round(avg_b, 1),
                        "avg_injected_est_tokens": round(avg_b / 4.0, 1),
                    }

                # Latency & compact measurements
                warm_pairs = [(q.query, qvec_by_id[q.query_id]) for q in sem_qs]
                warm_lat = b_mnemo.measure_warm_latency(
                    warm_pairs, iterations=20 if smoke else 100
                )
                cold_lat = b_mnemo.measure_cold_cli_breakdown(
                    tmpdir,
                    sem_qs[0].query if sem_qs else "auth jwt",
                    runs=2 if smoke else 7,
                )
                anchored_ref = next(
                    (q.target_ref for q in by_slice.get("abstention", []) if q.is_anchored_target and q.target_ref),
                    "src/auth/jwt_verifier.rs",
                )
                unanchored_ref = next(
                    (q.target_ref for q in by_slice.get("abstention", []) if q.is_abstention_target and q.target_ref),
                    "src/billing/tax_calculator.rs",
                )
                pretool_lat = b_mnemo.measure_pretool_use_latency(
                    anchored_ref, unanchored_ref, runs=5 if smoke else 25
                )
                compact_stats = b_mnemo.measure_compact_turn_folding(
                    tmpdir, corpus.turns, embedder
                )

                results["mnemo"] = {
                    "encrypted": True,
                    "cipher": "AES-256-GCM",
                    "disk_bytes": b_mnemo.disk_bytes,
                    "bytes_per_record": round(b_mnemo.disk_bytes / len(corpus.records), 1),
                    "bytes_per_live_record": round(
                        b_mnemo.disk_bytes / max(1, len(corpus.live_records)), 1
                    ),
                    "context_budgets": mnemo_budgets,
                    "avg_injected_bytes_at_8kb": mnemo_budgets["budget_8kb"]["avg_injected_bytes"],
                    "avg_injected_est_tokens_at_8kb": mnemo_budgets["budget_8kb"][
                        "avg_injected_est_tokens"
                    ],
                    "compact_turn_folding": compact_stats,
                    "latency": {
                        "warm_handle": warm_lat,
                        "cold_cli": cold_lat,
                        "pre_tool_use": pretool_lat,
                    },
                    "slices": mnemo_scores,
                }

                return {
                    "track": "A",
                    "name": "SWE Memory & Decision Provenance",
                    "mode": corpus.mode,
                    "seed": corpus.seed,
                    "embedder": {
                        "name": embedder.name,
                        "dimensions": embedder.dimensions,
                        "embed_corpus_and_queries_secs": embed_secs,
                    },
                    "corpus_stats": {
                        "total_records_written": len(corpus.records),
                        "live_records": len(corpus.live_records),
                        "superseded_records": len(corpus.superseded_records),
                        "archived_turns_for_compact": len(corpus.turns),
                        "total_queries": len(corpus.queries),
                        "queries_by_slice": {k: len(v) for k, v in by_slice.items()},
                    },
                    "baselines": results,
                }
            finally:
                b_sql.close()
                b_mnemo.close()
    finally:
        if hasattr(embedder, "close"):
            embedder.close()
