"""Zero-dependency LangGraph `BaseStore` adapter backed by an encrypted `.mnemo` file.

Implements the full sync + async LangGraph `BaseStore` surface:
- `get` / `aget`
- `put` / `aput`
- `delete` / `adelete`
- `search` / `asearch`
- `list_namespaces` / `alist_namespaces`
- `batch` / `abatch`

Enforces strict namespace segment-boundary isolation (`("user_1",)` NEVER
matches `("user_10",)`), stores items as deterministic keyed records
(`lg:<encoded_segments>::<encoded_key>`), and requires zero mandatory LangGraph
runtime imports (works with duck-typed LangGraph `Op` objects or plain dicts).
"""

from __future__ import annotations

import asyncio
import json
import math
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any, Iterable, Optional, Sequence, Tuple, Union
from urllib.parse import quote

LG_PREFIX = "lg:"
META_STORE = "_lg.store"
META_NS = "_lg.namespace"
META_KEY = "_lg.key"
META_VALUE = "_lg.value"
META_CREATED = "_lg.created_at"
META_UPDATED = "_lg.updated_at"

Namespace = Tuple[str, ...]


@dataclass
class Item:
    """LangGraph `BaseStore` Item shape."""

    value: dict[str, Any]
    key: str
    namespace: Namespace
    created_at: datetime
    updated_at: datetime


@dataclass
class SearchItem(Item):
    """LangGraph `BaseStore` SearchItem shape (with optional relevance score)."""

    score: Optional[float] = None


def validate_namespace(
    namespace: Sequence[str], *, allow_wildcard: bool = False
) -> Namespace:
    """Validate and normalize a namespace sequence into a strict tuple of strings."""
    if isinstance(namespace, (str, bytes)) or not isinstance(namespace, Sequence):
        raise TypeError("namespace must be a tuple or list of non-empty strings")
    out: list[str] = []
    for i, seg in enumerate(namespace):
        if not isinstance(seg, str) or len(seg) == 0:
            raise ValueError(f"namespace segment [{i}] must be a non-empty string")
        if "\x00" in seg:
            raise ValueError(f"namespace segment [{i}] must not contain NUL bytes")
        if not allow_wildcard and seg == "*":
            raise ValueError(
                f"namespace segment [{i}] cannot be wildcard '*' for concrete operations"
            )
        out.append(seg)
    return tuple(out)


def validate_key(key: str) -> str:
    """Validate a concrete item key."""
    if not isinstance(key, str) or len(key) == 0:
        raise ValueError("key must be a non-empty string")
    if "\x00" in key:
        raise ValueError("key must not contain NUL bytes")
    return key


def encode_slot_key(namespace: Sequence[str], key: str) -> str:
    """Unambiguous injective slot-key encoding identical to the TS adapter."""
    ns_part = "/".join(quote(seg, safe="") for seg in namespace)
    return f"{LG_PREFIX}{ns_part}::{quote(key, safe='')}"


def namespace_has_prefix(namespace: Sequence[str], prefix: Sequence[str]) -> bool:
    """Strict segment-boundary prefix match (`('user_1',)` NEVER matches `('user_10',)`)."""
    if not prefix:
        return True
    if len(namespace) < len(prefix):
        return False
    for ns_seg, p_seg in zip(namespace, prefix):
        if p_seg != "*" and ns_seg != p_seg:
            return False
    return True


def namespace_has_suffix(namespace: Sequence[str], suffix: Sequence[str]) -> bool:
    """Strict segment-boundary suffix match."""
    if not suffix:
        return True
    if len(namespace) < len(suffix):
        return False
    offset = len(namespace) - len(suffix)
    for i, s_seg in enumerate(suffix):
        if s_seg != "*" and namespace[offset + i] != s_seg:
            return False
    return True


def _is_superseded(meta: dict[str, Any]) -> bool:
    return bool(meta.get("_mnemo.superseded_by") or "_mnemo.invalid_at" in meta)


def _parse_iso(ts: Any, fallback_epoch: int) -> datetime:
    if isinstance(ts, str):
        try:
            normalized = ts[:-1] + "+00:00" if ts.endswith("Z") else ts
            return datetime.fromisoformat(normalized)
        except ValueError:
            pass
    return datetime.fromtimestamp(fallback_epoch or 0, tz=timezone.utc)


def _extract_item(rec: dict[str, Any]) -> Optional[Item]:
    if not isinstance(rec, dict):
        return None
    meta = rec.get("metadata")
    if not isinstance(meta, dict) or meta.get(META_STORE) is not True:
        return None
    if _is_superseded(meta):
        return None
    ns_raw = meta.get(META_NS)
    key = meta.get(META_KEY)
    if not isinstance(ns_raw, list) or not isinstance(key, str):
        return None
    val = meta.get(META_VALUE)
    if not isinstance(val, dict):
        val = {}
    created_at = _parse_iso(meta.get(META_CREATED), int(rec.get("created_at") or 0))
    updated_at = _parse_iso(meta.get(META_UPDATED), int(rec.get("created_at") or 0))
    return Item(
        value=val,
        key=key,
        namespace=tuple(str(s) for s in ns_raw),
        created_at=created_at,
        updated_at=updated_at,
    )


def _matches_filter(value: dict[str, Any], flt: Optional[dict[str, Any]]) -> bool:
    if not flt:
        return True
    if not isinstance(value, dict):
        return False
    for field, expected in flt.items():
        actual = value.get(field)
        if (
            isinstance(expected, dict)
            and len(expected) > 0
            and all(isinstance(k, str) and k.startswith("$") for k in expected)
        ):
            for op, rhs in expected.items():
                if op == "$eq":
                    if actual != rhs:
                        return False
                elif op == "$ne":
                    if actual == rhs:
                        return False
                elif op == "$gt":
                    if not (
                        isinstance(actual, (int, float))
                        and not isinstance(actual, bool)
                        and actual > rhs
                    ):
                        return False
                elif op == "$gte":
                    if not (
                        isinstance(actual, (int, float))
                        and not isinstance(actual, bool)
                        and actual >= rhs
                    ):
                        return False
                elif op == "$lt":
                    if not (
                        isinstance(actual, (int, float))
                        and not isinstance(actual, bool)
                        and actual < rhs
                    ):
                        return False
                elif op == "$lte":
                    if not (
                        isinstance(actual, (int, float))
                        and not isinstance(actual, bool)
                        and actual <= rhs
                    ):
                        return False
                elif op == "$in":
                    if not (isinstance(rhs, list) and actual in rhs):
                        return False
                else:
                    # RB-027.4: reject unrecognized '$' operators instead of silently passing.
                    return False
            continue
        if actual != expected:
            return False
    return True


def _build_indexable_text(
    namespace: Namespace,
    key: str,
    value: dict[str, Any],
    index: Union[bool, Sequence[str], None],
) -> str:
    if index is False:
        return " ".join((*namespace, key)).strip()
    parts: list[str] = []
    if isinstance(index, Sequence) and not isinstance(index, (str, bytes)) and len(index) > 0:
        for path in index:
            cur: Any = value
            for seg in str(path).split("."):
                if isinstance(cur, dict) and seg in cur:
                    cur = cur[seg]
                else:
                    cur = None
                    break
            if cur is not None:
                parts.append(cur if isinstance(cur, str) else json.dumps(cur))
    else:
        parts.append(json.dumps(value, sort_keys=True))
    body = " ".join(parts).strip()
    return body if body else " ".join((*namespace, key)).strip()


def _fallback_unit_vector(text: str, dimensions: int) -> list[float]:
    dim = max(1, int(dimensions))
    vec = [0.0] * dim
    for i, ch in enumerate(text):
        vec[i % dim] += ((ord(ch) % 31) + 1) / 31.0
    vec[0] += 0.5
    norm = math.sqrt(sum(x * x for x in vec)) or 1.0
    return [x / norm for x in vec]


def _op_attr(op: Any, name: str, default: Any = None) -> Any:
    if isinstance(op, dict):
        return op.get(name, default)
    return getattr(op, name, default)


def _op_has(op: Any, name: str) -> bool:
    if isinstance(op, dict):
        return name in op
    return hasattr(op, name)


class MnemoStore:
    """Sync + async LangGraph `BaseStore`-compatible encrypted store over `Mnemo`.

    Zero mandatory LangGraph import — plugs directly into LangGraph graphs as
    `store=MnemoStore(db)` or stands alone.
    """

    def __init__(
        self,
        db: Any,
        *,
        auto_flush: bool = True,
        agent_id: Optional[str] = None,
        visibility: str = "team",
    ) -> None:
        if db is None:
            raise TypeError("MnemoStore(db) requires an open mnemo_engine.Mnemo handle")
        self.db = db
        self.auto_flush = auto_flush
        self.agent_id = agent_id
        self.visibility = visibility
        self._cached_dims: Optional[int] = None

    def _dimensions(self) -> int:
        if self._cached_dims is None:
            st = self.db.stats()
            self._cached_dims = int(st["dimensions"])
        return self._cached_dims

    def _maybe_flush(self) -> None:
        if self.auto_flush and hasattr(self.db, "flush"):
            self.db.flush()

    def _all_live_items(self) -> list[Item]:
        all_recs = self.db.memories()
        by_slot: dict[str, Item] = {}
        for rec in all_recs:
            item = _extract_item(rec)
            if item is None:
                continue
            if self.agent_id is not None and rec.get("agent_id") != self.agent_id:
                continue
            slot = encode_slot_key(item.namespace, item.key)
            prev = by_slot.get(slot)
            if prev is None or item.updated_at >= prev.updated_at:
                by_slot[slot] = item
        return list(by_slot.values())

    # ------------------------------------------------------------------
    # Synchronous LangGraph BaseStore API
    # ------------------------------------------------------------------

    def get(
        self,
        namespace: Sequence[str],
        key: str,
        *,
        refresh_ttl: Optional[bool] = None,
    ) -> Optional[Item]:
        del refresh_ttl
        ns = validate_namespace(namespace)
        k = validate_key(key)
        slot_key = encode_slot_key(ns, k)
        chain = self.db.history(slot_key, agent_id=self.agent_id)
        if not chain:
            return None
        item = _extract_item(chain[0])
        if item is None or item.namespace != ns or item.key != k:
            return None
        return item

    def put(
        self,
        namespace: Sequence[str],
        key: str,
        value: Optional[dict[str, Any]],
        index: Union[bool, Sequence[str], None] = None,
        *,
        ttl: Optional[float] = None,
    ) -> None:
        ns = validate_namespace(namespace)
        k = validate_key(key)
        if value is None:
            self.delete(ns, k)
            return
        if not isinstance(value, dict):
            raise TypeError("MnemoStore.put value must be a dict or None")

        slot_key = encode_slot_key(ns, k)
        now_iso = datetime.now(tz=timezone.utc).isoformat()
        existing = self.get(ns, k)
        created_iso = existing.created_at.isoformat() if existing is not None else now_iso

        text = _build_indexable_text(ns, k, value, index)
        meta: dict[str, Any] = {
            META_STORE: True,
            META_NS: list(ns),
            META_KEY: k,
            META_VALUE: value,
            META_CREATED: created_iso,
            META_UPDATED: now_iso,
        }
        # RB-027.4: stamp per-segment metadata keys (`_lg.s0`, `_lg.s1`, ...) so
        # `search()` filters tenant namespaces BEFORE topK truncation.
        for i, seg in enumerate(ns):
            meta[f"_lg.s{i}"] = seg
        kwargs: dict[str, Any] = {
            "key": slot_key,
            "metadata": meta,
            "visibility": self.visibility,
        }
        if self.agent_id is not None:
            kwargs["agent_id"] = self.agent_id
        if ttl is not None:
            kwargs["ttl_secs"] = int(ttl * 60)

        try:
            self.db.remember_text(text, "semantic", **kwargs)
        except Exception as exc:
            # No embedder registered on handle — fall back cleanly to deterministic vector.
            if "embedder" in str(exc).lower():
                vec = _fallback_unit_vector(text, self._dimensions())
                self.db.remember(text, "semantic", vec, **kwargs)
            else:
                raise
        self._maybe_flush()

    def delete(self, namespace: Sequence[str], key: str) -> None:
        ns = validate_namespace(namespace)
        k = validate_key(key)
        slot_key = encode_slot_key(ns, k)
        chain = self.db.history(slot_key, agent_id=self.agent_id)
        if not chain:
            return
        for rec in chain:
            self.db.delete(rec["id"])
        self._maybe_flush()

    def search(
        self,
        namespace_prefix: Sequence[str],
        /,
        *,
        query: Optional[str] = None,
        filter: Optional[dict[str, Any]] = None,
        limit: int = 10,
        offset: int = 0,
        refresh_ttl: Optional[bool] = None,
    ) -> list[SearchItem]:
        del refresh_ttl
        prefix = validate_namespace(namespace_prefix, allow_wildcard=True)
        q = query.strip() if isinstance(query, str) else ""

        if q:
            fetch_k = max(100, (limit + offset) * 4)
            meta_filter: dict[str, Any] = {META_STORE: True}
            for i, seg in enumerate(prefix):
                if seg != "*":
                    meta_filter[f"_lg.s{i}"] = seg
            recall_kwargs: dict[str, Any] = {
                "top_k": fetch_k,
                "visibility": ["public", "team", "private"],
                "track_access": False,
                "filter": {"metadata": meta_filter},
            }
            if self.agent_id is not None:
                recall_kwargs["agent_id"] = self.agent_id
            try:
                hits = self.db.recall_text(q, **recall_kwargs)
            except Exception as exc:
                if "embedder" in str(exc).lower():
                    hits = self.db.recall(
                        [],
                        keywords=q,
                        **recall_kwargs,
                    )
                else:
                    raise
            if isinstance(hits, dict):
                hits = hits.get("hits", [])
            results: list[SearchItem] = []
            seen: set[str] = set()
            for h in hits:
                item = _extract_item(h)
                if item is None:
                    continue
                if self.agent_id is not None and h.get("agent_id") != self.agent_id:
                    continue
                if not namespace_has_prefix(item.namespace, prefix):
                    continue
                if not _matches_filter(item.value, filter):
                    continue
                slot = encode_slot_key(item.namespace, item.key)
                if slot in seen:
                    continue
                seen.add(slot)
                results.append(
                    SearchItem(
                        value=item.value,
                        key=item.key,
                        namespace=item.namespace,
                        created_at=item.created_at,
                        updated_at=item.updated_at,
                        score=float(h.get("score", 0.0)),
                    )
                )
            return results[offset : offset + limit]

        items = self._all_live_items()
        matched = [
            SearchItem(
                value=it.value,
                key=it.key,
                namespace=it.namespace,
                created_at=it.created_at,
                updated_at=it.updated_at,
                score=None,
            )
            for it in items
            if namespace_has_prefix(it.namespace, prefix)
            and _matches_filter(it.value, filter)
        ]
        matched.sort(key=lambda it: it.updated_at, reverse=True)
        return matched[offset : offset + limit]

    def list_namespaces(
        self,
        *,
        prefix: Optional[Sequence[str]] = None,
        suffix: Optional[Sequence[str]] = None,
        max_depth: Optional[int] = None,
        limit: int = 100,
        offset: int = 0,
        match_conditions: Optional[Sequence[Any]] = None,
    ) -> list[Namespace]:
        p_norm = (
            validate_namespace(prefix, allow_wildcard=True)
            if prefix is not None
            else None
        )
        s_norm = (
            validate_namespace(suffix, allow_wildcard=True)
            if suffix is not None
            else None
        )
        conds = list(match_conditions) if match_conditions else []

        unique: set[Namespace] = set()
        for item in self._all_live_items():
            ns = item.namespace
            if p_norm is not None and not namespace_has_prefix(ns, p_norm):
                continue
            if s_norm is not None and not namespace_has_suffix(ns, s_norm):
                continue

            ok = True
            for cond in conds:
                mtype = _op_attr(cond, "match_type") or _op_attr(cond, "matchType")
                path_raw = _op_attr(cond, "path")
                if path_raw is None:
                    continue
                path_norm = validate_namespace(path_raw, allow_wildcard=True)
                if mtype == "prefix" and not namespace_has_prefix(ns, path_norm):
                    ok = False
                    break
                if mtype == "suffix" and not namespace_has_suffix(ns, path_norm):
                    ok = False
                    break
            if not ok:
                continue

            if max_depth is not None and max_depth >= 0 and len(ns) > max_depth:
                ns = ns[:max_depth]
            unique.add(ns)

        ordered = sorted(unique)
        return ordered[offset : offset + limit]

    def batch(self, ops: Iterable[Any]) -> list[Any]:
        results: list[Any] = []
        for op in ops:
            if _op_has(op, "namespace_prefix") or _op_has(op, "namespacePrefix"):
                ns_prefix = (
                    _op_attr(op, "namespace_prefix")
                    if _op_has(op, "namespace_prefix")
                    else _op_attr(op, "namespacePrefix")
                )
                results.append(
                    self.search(
                        ns_prefix,
                        query=_op_attr(op, "query"),
                        filter=_op_attr(op, "filter"),
                        limit=int(_op_attr(op, "limit", 10) or 10),
                        offset=int(_op_attr(op, "offset", 0) or 0),
                    )
                )
            elif _op_has(op, "value"):
                self.put(
                    _op_attr(op, "namespace"),
                    _op_attr(op, "key"),
                    _op_attr(op, "value"),
                    index=_op_attr(op, "index"),
                )
                results.append(None)
            elif _op_has(op, "namespace") and _op_has(op, "key"):
                results.append(
                    self.get(_op_attr(op, "namespace"), _op_attr(op, "key"))
                )
            elif (
                _op_has(op, "match_conditions")
                or _op_has(op, "matchConditions")
                or _op_has(op, "prefix")
                or _op_has(op, "suffix")
                or _op_has(op, "max_depth")
                or _op_has(op, "maxDepth")
            ):
                results.append(
                    self.list_namespaces(
                        prefix=_op_attr(op, "prefix"),
                        suffix=_op_attr(op, "suffix"),
                        max_depth=_op_attr(op, "max_depth")
                        if _op_has(op, "max_depth")
                        else _op_attr(op, "maxDepth"),
                        limit=int(_op_attr(op, "limit", 100) or 100),
                        offset=int(_op_attr(op, "offset", 0) or 0),
                        match_conditions=_op_attr(op, "match_conditions")
                        if _op_has(op, "match_conditions")
                        else _op_attr(op, "matchConditions"),
                    )
                )
            else:
                raise TypeError(f"Unrecognized BaseStore batch operation: {op!r}")
        return results

    # ------------------------------------------------------------------
    # Asynchronous LangGraph BaseStore API (runs off event loop)
    # ------------------------------------------------------------------

    async def aget(
        self,
        namespace: Sequence[str],
        key: str,
        *,
        refresh_ttl: Optional[bool] = None,
    ) -> Optional[Item]:
        return await asyncio.to_thread(
            self.get, namespace, key, refresh_ttl=refresh_ttl
        )

    async def aput(
        self,
        namespace: Sequence[str],
        key: str,
        value: Optional[dict[str, Any]],
        index: Union[bool, Sequence[str], None] = None,
        *,
        ttl: Optional[float] = None,
    ) -> None:
        await asyncio.to_thread(self.put, namespace, key, value, index, ttl=ttl)

    async def adelete(self, namespace: Sequence[str], key: str) -> None:
        await asyncio.to_thread(self.delete, namespace, key)

    async def asearch(
        self,
        namespace_prefix: Sequence[str],
        /,
        *,
        query: Optional[str] = None,
        filter: Optional[dict[str, Any]] = None,
        limit: int = 10,
        offset: int = 0,
        refresh_ttl: Optional[bool] = None,
    ) -> list[SearchItem]:
        return await asyncio.to_thread(
            self.search,
            namespace_prefix,
            query=query,
            filter=filter,
            limit=limit,
            offset=offset,
            refresh_ttl=refresh_ttl,
        )

    async def alist_namespaces(
        self,
        *,
        prefix: Optional[Sequence[str]] = None,
        suffix: Optional[Sequence[str]] = None,
        max_depth: Optional[int] = None,
        limit: int = 100,
        offset: int = 0,
        match_conditions: Optional[Sequence[Any]] = None,
    ) -> list[Namespace]:
        return await asyncio.to_thread(
            self.list_namespaces,
            prefix=prefix,
            suffix=suffix,
            max_depth=max_depth,
            limit=limit,
            offset=offset,
            match_conditions=match_conditions,
        )

    async def abatch(self, ops: Iterable[Any]) -> list[Any]:
        ops_list = list(ops)
        return await asyncio.to_thread(self.batch, ops_list)
