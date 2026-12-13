"""Tests for `mnemo_engine.integrations` (LangGraph BaseStore + typed tools + MnemoCache).

Zero mandatory framework runtime dependencies — exercises both sync and async
paths, strict namespace segment-boundary isolation (`('user_1',)` NEVER matches
`('user_10',)`), typed callables for PydanticAI / OpenAI Agents / CrewAI, and
encrypted exact + semantic caching.
"""

from __future__ import annotations

import asyncio
import inspect
import math
import os
import tempfile
from dataclasses import dataclass
from typing import Any, Optional

import mnemo_engine
from mnemo_engine.integrations.langgraph import (
    MnemoStore,
    encode_slot_key,
    namespace_has_prefix,
)
from mnemo_engine.integrations.tools import MnemoCache, mnemo_tools


def _deterministic_embed(texts: list[str]) -> list[list[float]]:
    out: list[list[float]] = []
    for text in texts:
        vec = [0.0, 0.0, 0.0, 0.0]
        for i, ch in enumerate(text):
            vec[i % 4] += ((ord(ch) % 31) + 1) / 31.0
        vec[0] += 0.5
        norm = math.sqrt(sum(x * x for x in vec)) or 1.0
        out.append([x / norm for x in vec])
    return out


_TEST_KEY = mnemo_engine.generate_key()


def _open_temp_db(path: str, *, with_embedder: bool = True) -> Any:
    db = mnemo_engine.open_with_key(path, _TEST_KEY, dimensions=4)
    if with_embedder:
        db.set_embedder(
            _deterministic_embed,
            name="test-det",
            dimensions=4,
            normalize=True,
        )
    return db


def test_langgraph_store_sync_and_segment_boundary() -> None:
    assert namespace_has_prefix(("user_10",), ("user_1",)) is False
    assert namespace_has_prefix(("user_1", "prefs"), ("user_1",)) is True
    assert encode_slot_key(("a/b", "c"), "k") != encode_slot_key(("a", "b/c"), "k")

    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "lg_sync.mnemo")
        with _open_temp_db(path) as db:
            store = MnemoStore(db)
            store.put(
                ("user_1", "prefs"),
                "theme",
                {"theme": "dark", "score": 10, "note": "prefers dark mode"},
            )
            store.put(
                ("user_1", "notes"),
                "n1",
                {"topic": "rust", "score": 4, "note": "uses rust engine"},
            )
            store.put(
                ("user_10", "prefs"),
                "theme",
                {"theme": "light", "score": 99, "note": "user_10 prefers dark mode too"},
            )
            store.put(
                ("user_10",),
                "profile",
                {"role": "admin", "note": "user_10 profile"},
            )

            got = store.get(("user_1", "prefs"), "theme")
            assert got is not None
            assert got.namespace == ("user_1", "prefs")
            assert got.key == "theme"
            assert got.value["theme"] == "dark"

            # Strict segment boundary: ('user_1',) MUST NEVER return ('user_10', ...).
            u1_all = store.search(("user_1",), limit=20)
            assert len(u1_all) == 2
            assert all(it.namespace[0] == "user_1" for it in u1_all)
            assert not any(it.namespace[0] == "user_10" for it in u1_all)

            # Strict segment boundary WITH semantic query as well!
            u1_q = store.search(("user_1",), query="prefers dark mode", limit=20)
            assert len(u1_q) >= 1
            assert all(it.namespace[0] == "user_1" for it in u1_q)
            assert not any(it.namespace[0] == "user_10" for it in u1_q)

            # Filter operator ($gte) + pagination.
            filtered = store.search(("user_1",), filter={"score": {"$gte": 8}})
            assert len(filtered) == 1
            assert filtered[0].key == "theme"

            # list_namespaces: prefix, suffix, max_depth.
            assert store.list_namespaces(prefix=("user_1",)) == [
                ("user_1", "notes"),
                ("user_1", "prefs"),
            ]
            assert store.list_namespaces(suffix=("prefs",)) == [
                ("user_1", "prefs"),
                ("user_10", "prefs"),
            ]
            assert store.list_namespaces(max_depth=1) == [("user_1",), ("user_10",)]

            # Duck-typed LangGraph Op objects in batch().
            @dataclass
            class _PutOp:
                namespace: tuple[str, ...]
                key: str
                value: Optional[dict[str, Any]]
                index: Any = None

            @dataclass
            class _GetOp:
                namespace: tuple[str, ...]
                key: str

            @dataclass
            class _SearchOp:
                namespace_prefix: tuple[str, ...]
                query: Optional[str] = None
                filter: Optional[dict[str, Any]] = None
                limit: int = 10
                offset: int = 0

            res = store.batch(
                [
                    _PutOp(("user_2",), "k1", {"ok": True}),
                    _GetOp(("user_2",), "k1"),
                    _SearchOp(("user_2",)),
                    {"prefix": ("user_2",)},
                ]
            )
            assert res[0] is None
            assert res[1] is not None and res[1].value["ok"] is True
            assert len(res[2]) == 1
            assert res[3] == [("user_2",)]

            # Delete & put(..., None).
            store.delete(("user_1", "notes"), "n1")
            assert store.get(("user_1", "notes"), "n1") is None
            store.put(("user_2",), "k1", None)
            assert store.get(("user_2",), "k1") is None

        # Persistence across reopen without embedder registered.
        with _open_temp_db(path, with_embedder=False) as db2:
            store2 = MnemoStore(db2)
            persisted = store2.get(("user_1", "prefs"), "theme")
            assert persisted is not None and persisted.value["theme"] == "dark"
            store2.put(("user_3",), "no_emb", {"val": 123})
            got3 = store2.get(("user_3",), "no_emb")
            assert got3 is not None and got3.value["val"] == 123


def test_langgraph_store_async_and_segment_boundary() -> None:
    async def _run() -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "lg_async.mnemo")
            with _open_temp_db(path) as db:
                store = MnemoStore(db)
                await store.aput(("user_1", "mem"), "m1", {"text": "alpha note"})
                await store.aput(("user_10", "mem"), "m1", {"text": "alpha note for ten"})

                it = await store.aget(("user_1", "mem"), "m1")
                assert it is not None and it.value["text"] == "alpha note"

                hits = await store.asearch(("user_1",), query="alpha note", limit=10)
                assert len(hits) == 1
                assert hits[0].namespace == ("user_1", "mem")

                ns_list = await store.alist_namespaces(prefix=("user_1",))
                assert ns_list == [("user_1", "mem")]

                batch_out = await store.abatch(
                    [
                        {"namespace": ("user_1", "mem"), "key": "m2", "value": {"v": 2}},
                        {"namespace": ("user_1", "mem"), "key": "m2"},
                    ]
                )
                assert batch_out[0] is None
                assert batch_out[1] is not None and batch_out[1].value["v"] == 2

                await store.adelete(("user_1", "mem"), "m2")
                assert await store.aget(("user_1", "mem"), "m2") is None

    asyncio.run(_run())


def test_mnemo_tools_and_cache() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "tools.mnemo")
        with _open_temp_db(path) as db:
            tools = mnemo_tools(db)
            assert [fn.__name__ for fn in tools] == [
                "mnemo_recall",
                "mnemo_remember",
                "mnemo_why",
                "mnemo_brief",
                "mnemo_confirm",
            ]
            # Every callable carries non-empty docstring & typed signature annotations.
            for fn in tools:
                assert fn.__doc__ and len(fn.__doc__.strip()) > 20
                sig = inspect.signature(fn)
                assert sig.return_annotation is not inspect.Signature.empty
                for p in sig.parameters.values():
                    assert p.annotation is not inspect.Parameter.empty

            recall_fn, remember_fn, why_fn, brief_fn, confirm_fn = tools

            # Remember unconfirmed fact (with secret & home path) + private fact.
            rem = remember_fn(
                "Use jittered backoff for Stripe 429; avoid sk-live-1234567890abcdef1234567890abcdef and /Users/alice/secret",
                key="decision.webhooks",
                refs=["file:src/webhooks.py"],
            )
            assert rem["outcome"] == "added"

            remember_fn(
                "TOP SECRET private note about src/webhooks.py",
                key="private.secret",
                refs=["file:src/webhooks.py"],
                visibility="private",
                confirm=True,
            )

            # Confirm decision.webhooks.
            conf = confirm_fn(
                "decision.webhooks",
                refs=["pr:42"],
                confirmed_by="alice",
            )
            assert conf["metadata"].get("_mnemo.confirmed_at") is not None

            # why() returns known [Fact], redacts secret & home path, excludes private.
            why_rep = why_fn("file:src/webhooks.py")
            assert why_rep["status"] == "known"
            assert len(why_rep["facts"]) == 1
            assert "TOP SECRET private note" not in why_rep["rendered"]
            assert "sk-live-1234567890abcdef1234567890abcdef" not in why_rep["rendered"]
            assert "/Users/alice/" not in why_rep["rendered"]

            # why() unknown target hits [Unknown] gate.
            why_unk = why_fn("file:src/nonexistent.py")
            assert why_unk["status"] == "unknown"
            assert why_unk["status_badge"] == "[Unknown]"

            # brief() excludes private and redacts secrets + home paths.
            brief_rep = brief_fn(pr=True)
            assert "decision.webhooks" in brief_rep["markdown"]
            assert "TOP SECRET private note" not in brief_rep["markdown"]
            assert "sk-live-1234567890abcdef1234567890abcdef" not in brief_rep["markdown"]
            assert "/Users/alice/" not in brief_rep["markdown"]

            # recall() with confirmed_only=True finds decision.webhooks.
            hits = recall_fn("Stripe webhook backoff", confirmed_only=True, top_k=5)
            assert any(h["metadata"].get("_mnemo.key") == "decision.webhooks" for h in hits)
            assert not any(h["metadata"].get("_mnemo.key") == "private.secret" for h in hits)

            # MnemoCache exact + decorator + semantic.
            cache = MnemoCache(db, namespace="llm-tools", ttl_secs=3600)
            assert cache.get("missing") is None
            cache.set("k1", {"answer": 42})
            assert cache.get("k1") == {"answer": 42}

            calls = {"n": 0}

            @cache.cached()
            def expensive(x: int) -> dict[str, int]:
                calls["n"] += 1
                return {"doubled": x * 2}

            assert expensive(21) == {"doubled": 42}
            assert expensive(21) == {"doubled": 42}
            assert calls["n"] == 1

            cache.put_semantic(
                "sem1",
                [1.0, 0.0, 0.0, 0.0],
                {"summary": "cached semantic"},
                model="test-model",
            )
            sem_hit = cache.get_semantic(
                [0.99, 0.01, 0.0, 0.0],
                model="test-model",
                threshold=0.95,
            )
            assert sem_hit is not None
            assert sem_hit["value"] == {"summary": "cached semantic"}
            assert sem_hit["similarity"] >= 0.95


def run_all() -> None:
    test_langgraph_store_sync_and_segment_boundary()
    test_langgraph_store_async_and_segment_boundary()
    test_mnemo_tools_and_cache()
    print("  ok: integrations (LangGraph MnemoStore sync/async + mnemo_tools + MnemoCache)")


if __name__ == "__main__":
    run_all()
