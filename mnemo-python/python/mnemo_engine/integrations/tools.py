"""Zero-dependency typed Python tools & LLM cache for PydanticAI, OpenAI Agents
Python SDK, and CrewAI (`REV-033.3`).

- `mnemo_tools(db, ...)`: returns 5 clean, strictly-typed Python callables with
  explicit annotations and docstrings (`mnemo_recall`, `mnemo_remember`,
  `mnemo_why`, `mnemo_brief`, `mnemo_confirm`) that plug directly into
  PydanticAI (`Agent(..., tools=mnemo_tools(db))`), OpenAI Agents Python SDK
  (`[function_tool(fn) for fn in mnemo_tools(db)]`), and CrewAI with zero
  framework imports.
- `MnemoCache(db, namespace="llm", ttl_secs=3600)`: exact-key and semantic
  encrypted caching helper + decorator for LLM and tool calls.
"""

from __future__ import annotations

import functools
import hashlib
import json
from typing import Any, Callable, List, Optional, Sequence, TypeVar

T = TypeVar("T")


def _maybe_flush(db: Any, auto_flush: bool) -> None:
    if auto_flush and hasattr(db, "flush"):
        db.flush()


def mnemo_tools(
    db: Any,
    *,
    auto_flush: bool = True,
    default_top_k: int = 5,
    default_max_bytes: Optional[int] = None,
    default_confirmed_only: bool = False,
    default_agent_id: Optional[str] = None,
    confirmed_via: str = "mcp",
) -> List[Callable[..., Any]]:
    """Return 5 typed Python tool functions bound to an open `Mnemo` handle.

    The returned functions carry full type annotations and clear docstrings so
    PydanticAI, OpenAI Agents Python SDK, and CrewAI inspect their schemas
    automatically with zero adapter bloat.
    """
    if db is None:
        raise TypeError("mnemo_tools(db) requires an open mnemo_engine.Mnemo handle")

    def mnemo_recall(
        query: str,
        top_k: int = default_top_k,
        max_bytes: Optional[int] = default_max_bytes,
        confirmed_only: bool = default_confirmed_only,
        keywords: Optional[str] = None,
    ) -> Any:
        """Search encrypted MNemo memory by natural-language query.

        Args:
            query: Natural-language question or topic to recall.
            top_k: Maximum number of ranked hits to return.
            max_bytes: Optional UTF-8 byte cap for returned hit contents.
            confirmed_only: When True, return only explicitly confirmed [Fact] records.
            keywords: Optional exact identifiers or keywords for hybrid BM25 recall.
        """
        q = query.strip()
        if not q:
            raise ValueError("mnemo_recall requires a non-empty query")
        kwargs: dict[str, Any] = {
            "top_k": top_k,
            "confirmed_only": confirmed_only,
        }
        if max_bytes is not None:
            kwargs["max_bytes"] = max_bytes
        if keywords is not None:
            kwargs["keywords"] = keywords
        try:
            return db.recall_text(q, **kwargs)
        except Exception as exc:
            if "embedder" in str(exc).lower():
                kw = keywords if keywords is not None else q
                return db.recall([], keywords=kw, **kwargs)
            raise

    def mnemo_remember(
        text: str,
        key: Optional[str] = None,
        memory_type: str = "semantic",
        refs: Optional[List[str]] = None,
        confirm: bool = False,
        confirmed_by: Optional[str] = None,
        visibility: Optional[str] = None,
        importance: Optional[float] = None,
    ) -> Any:
        """Store a durable fact or decision in encrypted MNemo memory.

        Args:
            text: Concise fact or decision to persist.
            key: Optional stable key (e.g. 'decision.auth') so newer writes supersede prior versions.
            memory_type: One of 'episodic', 'semantic', 'procedural', 'working'.
            refs: Optional artifact refs such as ['file:src/auth.py', 'pr:42'].
            confirm: When True, immediately promote this record to a confirmed [Fact].
            confirmed_by: Optional actor name when confirm is True.
            visibility: Optional visibility ('public', 'team', or 'private').
            importance: Optional importance score in [0.0, 1.0].
        """
        body = text.strip()
        if not body:
            raise ValueError("mnemo_remember requires non-empty text")
        kwargs: dict[str, Any] = {
            "key": key,
            "refs": refs,
            "confirm": confirm,
            "confirmed_by": confirmed_by,
        }
        if default_agent_id is not None:
            kwargs["agent_id"] = default_agent_id
        if visibility is not None:
            kwargs["visibility"] = visibility
        if importance is not None:
            kwargs["importance"] = importance
        res = db.remember_text(body, memory_type, **kwargs)
        _maybe_flush(db, auto_flush)
        return res

    def mnemo_why(
        target: str,
        as_of: Optional[int] = None,
        between: Optional[str] = None,
        budget_bytes: int = 6144,
    ) -> dict[str, Any]:
        """Explain decision provenance and supersession lineage for a ref, key, or question.

        Args:
            target: File ref ('file:src/auth.py'), key, ULID, or question.
            as_of: Optional unix timestamp upper bound for historical queries.
            between: Optional date range ('YYYY-MM-DD..YYYY-MM-DD').
            budget_bytes: Maximum byte budget for the rendered text summary.
        """
        t = target.strip()
        if not t:
            raise ValueError("mnemo_why requires a non-empty target")
        return db.why(
            t,
            as_of=as_of,
            between=between,
            budget_bytes=budget_bytes,
        )

    def mnemo_brief(
        since: Optional[str] = None,
        ref_prefix: Optional[str] = None,
        pr: bool = False,
        budget_bytes: int = 8192,
    ) -> dict[str, Any]:
        """Generate a read-only, privacy-safe Markdown decision brief.

        Args:
            since: Optional start date ('YYYY-MM-DD') or git revision.
            ref_prefix: Optional artifact ref prefix filter (e.g. 'file:src/').
            pr: When True, emit Mnemo-Ref commit trailers for pull requests.
            budget_bytes: Maximum byte budget for the rendered Markdown output.
        """
        return db.brief(
            since=since,
            ref_prefix=ref_prefix,
            pr=pr,
            budget_bytes=budget_bytes,
        )

    def mnemo_confirm(
        id_or_key: str,
        refs: Optional[List[str]] = None,
        confirmed_by: Optional[str] = None,
    ) -> dict[str, Any]:
        """Promote an unconfirmed record or hypothesis to an authoritative confirmed [Fact].

        Args:
            id_or_key: Memory ULID or live keyed slot name.
            refs: Optional artifact refs to attach (e.g. ['file:src/auth.py', 'pr:42']).
            confirmed_by: Optional confirming actor name.
        """
        target = id_or_key.strip()
        if not target:
            raise ValueError("mnemo_confirm requires a non-empty id_or_key")
        res = db.confirm(
            target,
            refs=refs,
            confirmed_by=confirmed_by,
            confirmed_via=confirmed_via,
        )
        _maybe_flush(db, auto_flush)
        return res

    return [mnemo_recall, mnemo_remember, mnemo_why, mnemo_brief, mnemo_confirm]


class MnemoCache:
    """Encrypted exact-key and semantic result cache helper & decorator."""

    def __init__(
        self,
        db: Any,
        *,
        namespace: str = "llm",
        ttl_secs: Optional[int] = 3600,
        auto_flush: bool = True,
    ) -> None:
        if db is None:
            raise TypeError("MnemoCache(db) requires an open mnemo_engine.Mnemo handle")
        self.db = db
        self.namespace = namespace
        self.ttl_secs = ttl_secs
        self.auto_flush = auto_flush

    def get(self, key: str) -> Optional[Any]:
        """Retrieve and JSON-decode an exact-key cached entry, or return None."""
        hit = self.db.cache_get(self.namespace, key)
        if hit is None:
            return None
        raw = hit["value"]
        if hit.get("content_type") == "application/json":
            return json.loads(raw.decode("utf-8"))
        return raw.decode("utf-8")

    def set(
        self,
        key: str,
        value: Any,
        *,
        ttl_secs: Optional[int] = None,
    ) -> None:
        """JSON-encode and persist an exact-key cache entry."""
        eff_ttl = self.ttl_secs if ttl_secs is None else ttl_secs
        if isinstance(value, (bytes, bytearray)):
            payload = bytes(value)
            ct = "application/octet-stream"
        else:
            payload = json.dumps(value, sort_keys=True).encode("utf-8")
            ct = "application/json"
        self.db.cache_put(
            self.namespace,
            key,
            payload,
            content_type=ct,
            ttl_secs=eff_ttl,
        )
        _maybe_flush(self.db, self.auto_flush)

    def put_semantic(
        self,
        key: str,
        vector: Sequence[float],
        value: Any,
        *,
        model: str,
        ttl_secs: Optional[int] = None,
    ) -> None:
        """Persist a semantic-cache entry indexed by `vector` and `model`."""
        eff_ttl = self.ttl_secs if ttl_secs is None else ttl_secs
        payload = json.dumps(value, sort_keys=True).encode("utf-8")
        self.db.cache_put_semantic(
            self.namespace,
            key,
            list(vector),
            payload,
            model=model,
            content_type="application/json",
            ttl_secs=eff_ttl,
        )
        _maybe_flush(self.db, self.auto_flush)

    def get_semantic(
        self,
        query_vector: Sequence[float],
        *,
        model: str,
        threshold: float = 0.97,
    ) -> Optional[dict[str, Any]]:
        """Look up a semantic-cache hit returning `{'value': ..., 'similarity': ...}` or None."""
        hit = self.db.cache_get_semantic(
            self.namespace,
            list(query_vector),
            model=model,
            threshold=threshold,
        )
        if hit is None:
            return None
        raw = hit["value"]
        decoded = (
            json.loads(raw.decode("utf-8"))
            if hit.get("content_type") == "application/json"
            else raw.decode("utf-8")
        )
        return {
            "value": decoded,
            "similarity": float(hit["similarity"]),
        }

    def cached(
        self,
        *,
        key_fn: Optional[Callable[..., str]] = None,
        ttl_secs: Optional[int] = None,
    ) -> Callable[[Callable[..., T]], Callable[..., T]]:
        """Decorator caching deterministic JSON-serializable function results."""

        def decorator(fn: Callable[..., T]) -> Callable[..., T]:
            @functools.wraps(fn)
            def wrapper(*args: Any, **kwargs: Any) -> T:
                if key_fn is not None:
                    cache_key = key_fn(*args, **kwargs)
                else:
                    raw = json.dumps(
                        {"fn": fn.__qualname__, "args": args, "kwargs": kwargs},
                        sort_keys=True,
                        default=str,
                    )
                    cache_key = hashlib.sha256(raw.encode("utf-8")).hexdigest()
                hit = self.get(cache_key)
                if hit is not None:
                    return hit
                result = fn(*args, **kwargs)
                self.set(cache_key, result, ttl_secs=ttl_secs)
                return result

            return wrapper

        return decorator
