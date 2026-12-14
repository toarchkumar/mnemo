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

            # Filter operator ($gte) + pagination + RB-027.4 bool vs numeric & unknown '$'.
            filtered = store.search(("user_1",), filter={"score": {"$gte": 8}})
            assert len(filtered) == 1
            assert filtered[0].key == "theme"
            store.put(("user_1", "flags"), "f1", {"flag": True, "score": 5})
            assert store.search(("user_1", "flags"), filter={"flag": {"$gt": 0}}) == []
            assert store.search(("user_1", "flags"), filter={"flag": {"$gte": 1}}) == []
            assert store.search(("user_1", "flags"), filter={"flag": {"$eq": True}}) != []
            assert store.search(("user_1",), filter={"score": {"$bogus": 1}}) == []
            store.delete(("user_1", "flags"), "f1")

            # RB-027.4: multi-tenant recall starvation regression — >100 items in another
            # tenant MUST NOT starve search(("user_target",), query=...).
            bulk = MnemoStore(db, auto_flush=False)
            for i in range(110):
                bulk.put(
                    ("user_noisy", "notes"),
                    f"n{i}",
                    {"note": f"quantum flux widget announcement number {i}"},
                )
            bulk.put(
                ("user_target", "notes"),
                "target_hit",
                {"note": "quantum flux widget announcement target"},
            )
            db.flush()
            target_hits = store.search(
                ("user_target",),
                query="quantum flux widget announcement",
                limit=5,
            )
            assert len(target_hits) == 1
            assert target_hits[0].key == "target_hit"
            assert target_hits[0].namespace == ("user_target", "notes")
            for i in range(110):
                bulk.delete(("user_noisy", "notes"), f"n{i}")
            bulk.delete(("user_target", "notes"), "target_hit")
            db.flush()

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


def test_rb027_provenance_idempotency_redaction_and_brainset() -> None:
    """RB-027.1 + RB-027.4: keyed confirm idempotency, full why redaction, PyBrainSet provenance."""
    with tempfile.TemporaryDirectory() as tmp:
        primary_path = os.path.join(tmp, "primary.mnemo")
        team_path = os.path.join(tmp, "team.mnemo")

        with _open_temp_db(primary_path) as db:
            # RB-027.1: conflicting epistemic='hypothesis' + confirm=True raises InvalidArgumentError.
            try:
                db.remember_text(
                    "bad",
                    "semantic",
                    key="k.bad",
                    epistemic="hypothesis",
                    confirm=True,
                )
                raise AssertionError("expected InvalidArgumentError")
            except mnemo_engine.InvalidArgumentError:
                pass

            # RB-027.1: repeated keyed remember_text(confirm=True) is idempotent (outcome='unchanged').
            r1 = db.remember_text(
                "Keep WAL single-fsync",
                "semantic",
                key="decision.wal",
                refs=["file:src/wal.rs"],
                confirm=True,
                confirmed_by="alice /Users/alice/id_rsa",
            )
            assert r1["outcome"] == "added"
            m1 = db.get(r1["id"])
            t1 = m1["metadata"]["_mnemo.confirmed_at"]
            assert t1 is not None

            r2 = db.remember_text(
                "Keep WAL single-fsync",
                "semantic",
                key="decision.wal",
                refs=["file:src/wal.rs"],
                confirm=True,
                confirmed_by="alice /Users/alice/id_rsa",
            )
            assert r2["outcome"] == "unchanged"
            assert r2["id"] == r1["id"]
            assert db.get(r2["id"])["metadata"]["_mnemo.confirmed_at"] == t1

            # RB-027.4: add task, finding, and open essence question with secrets + home paths.
            db.set_author("planner-a")
            db.task_add(
                "Rotate sk-live-1234567890abcdef1234567890abcdef in /Users/alice/wal.rs",
                role="worker",
                refs=["file:src/wal.rs", "file:/Users/alice/secret.rs"],
            )
            db.finding_add(
                "RB-999.1",
                "CORRECTNESS",
                "MEDIUM",
                "Check /home/bob/private and ghp_1234567890abcdef1234567890abcdef1234",
                refs=["file:src/wal.rs"],
            )
            db.essence_add(
                "open",
                "Verify /Users/alice/wal-question with sk-live-1234567890abcdef1234567890abcdef",
                project=True,
                refs=["file:src/wal.rs"],
            )
            db.flush()

            rep = db.why("file:src/wal.rs")
            blob = str(rep)
            assert "sk-live-1234567890abcdef1234567890abcdef" not in blob
            assert "ghp_1234567890abcdef1234567890abcdef1234" not in blob
            assert "/Users/alice/" not in blob
            assert "/home/bob/" not in blob
            assert rep["status"] == "known"
            assert len(rep["related_tasks"]) >= 1
            assert len(rep["related_findings"]) >= 1
            assert len(rep["open_questions"]) >= 1

        with _open_temp_db(team_path) as team_db:
            team_db.remember_text(
                "Team TLS 1.3 policy",
                "semantic",
                key="standard.tls",
                refs=["file:src/tls.rs"],
                confirm=True,
            )
            team_db.remember_text(
                "Unconfirmed TLS note",
                "semantic",
                key="note.tls",
                refs=["file:src/tls.rs"],
            )
            team_db.flush()

        # RB-027.4: PyBrainSet why(), recall_text/recall(confirmed_only=True),
        # remember_text(refs/confirm/confirmed_by) + mnemo_tools(brains) mnemo_why.
        with mnemo_engine.BrainSet(primary_path, key=_TEST_KEY) as brains:
            brains.set_embedder(_deterministic_embed, "test-det", 4, normalize=True)
            brains.attach("team", team_path, mode="ro", key=_TEST_KEY)

            # Idempotent keyed confirm via PyBrainSet.remember_text.
            b_idem = brains.remember_text(
                "Keep WAL single-fsync",
                key="decision.wal",
                refs=["file:src/wal.rs"],
                confirm=True,
                confirmed_by="alice /Users/alice/id_rsa",
            )
            assert b_idem["outcome"] == "unchanged"

            # confirmed_only=True on PyBrainSet.recall_text & recall.
            conf_hits = brains.recall_text("TLS policy note", top_k=10, confirmed_only=True)
            assert any(h["metadata"].get("_mnemo.key") == "standard.tls" for h in conf_hits)
            assert not any(h["metadata"].get("_mnemo.key") == "note.tls" for h in conf_hits)

            vec = _deterministic_embed(["TLS policy note"])[0]
            conf_vec = brains.recall(vec, top_k=10, confirmed_only=True)
            assert any(h["metadata"].get("_mnemo.key") == "standard.tls" for h in conf_vec)
            assert not any(h["metadata"].get("_mnemo.key") == "note.tls" for h in conf_vec)

            # PyBrainSet.why() + mnemo_tools(brains) mnemo_why().
            # RB-026.3 strict [Unknown] gate: when only an attached brain has a confirmed
            # fact (primary has 0), status is "unknown_primary_attached_only".
            fed_why = brains.why("file:src/tls.rs")
            assert fed_why["status"] == "unknown_primary_attached_only"
            assert fed_why["federated"] is True
            assert len(fed_why["facts"]) == 1
            assert fed_why["facts"][0]["brain"] == "team"

            _, _, brain_why_fn, _, _ = mnemo_tools(brains)
            tool_why = brain_why_fn("file:src/wal.rs")
            assert tool_why["status"] == "known"
            assert "/Users/alice/" not in str(tool_why)


def test_v0280_commit_pinned_and_policy_parity() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "v0280.mnemo")
        with _open_temp_db(path) as db:
            # 1. Read-only policy() inspection + reserved policy.* tamper guard.
            pol = db.policy()
            assert pol["merge_conflict"] is False
            assert pol["policy"]["secrets"] == "off"
            assert pol["policy"]["pii"] == "off"
            try:
                db.remember_text("tamper", "semantic", key="policy.privacy")
                raise AssertionError("expected policy.* write to fail")
            except mnemo_engine.InvalidArgumentError:
                pass

            # 2. commit_deltas() dry_run -> live commit -> idempotent replay -> conflict.
            batch = {
                "event_id": "evt-py-001",
                "commit_message": "Atomic lease + pinned rule",
                "facts": [
                    {
                        "key": "rule.no-force-push",
                        "content": "Never force push to main or release branches.",
                        "memory_type": "procedural",
                        "refs": ["file:CONTRIBUTING.md"],
                        "confirm": True,
                        "confirmed_by": "planner",
                        "pinned": True,
                        "pin_scope": "git",
                    },
                    {
                        "key": "fact.lease-owner",
                        "content": "Primary lease belongs to worker-a.",
                        "memory_type": "semantic",
                        "epistemic": "hypothesis",
                        "pinned": True,
                        "pin_scope": "ops",
                    },
                ],
                "dry_run": True,
            }
            dry = db.commit_deltas(batch)
            assert dry["dry_run"] is True
            assert dry["already_applied"] is False
            assert dry["facts_added"] == 2
            assert dry["txn_id"] is None
            assert len(db.pinned()["items"]) == 0

            batch["dry_run"] = False
            live = db.commit_deltas(batch)
            assert live["dry_run"] is False
            assert live["already_applied"] is False
            assert live["facts_added"] == 2
            assert live["event_id"] == "evt-py-001"
            assert live["commit_message"] == "Atomic lease + pinned rule"
            assert live["txn_id"] is not None
            assert len(live["fact_outcomes"]) == 2
            assert live["fact_outcomes"][0]["confirmed"] is True

            replay = db.commit_deltas(batch)
            assert replay["already_applied"] is True
            assert replay["txn_id"] is None

            conflict = dict(batch)
            conflict["facts"] = [
                {
                    "key": "rule.no-force-push",
                    "content": "Conflicting payload under same event_id",
                    "memory_type": "procedural",
                }
            ]
            try:
                db.commit_deltas(conflict)
                raise AssertionError("expected event_id conflict to fail")
            except mnemo_engine.InvalidArgumentError:
                pass

            # 3. pinned() deterministic zero-omission, overflow error, unlimited, visibility.
            db.remember_text(
                "Private pinned secret note",
                "semantic",
                key="priv.rule",
                visibility="private",
                pinned=True,
                pin_scope="git",
            )
            all_pin = db.pinned()
            keys = [it["key"] for it in all_pin["items"]]
            assert keys == ["rule.no-force-push", "fact.lease-owner"]
            git_pin = db.pinned(scope="git")
            assert [it["key"] for it in git_pin["items"]] == ["rule.no-force-push"]
            assert "Never force push" in git_pin["rendered"]

            try:
                db.pinned(budget_bytes=10)
                raise AssertionError("expected PinnedOverflow InvalidArgumentError")
            except mnemo_engine.InvalidArgumentError as err:
                assert "overflow" in str(err).lower()

            unlim = db.pinned(budget_bytes=10, unlimited=True)
            assert len(unlim["items"]) == 2

            # 4. RB-028.4: update() pinned/pin_scope unpin + commit_deltas YYYY-MM-DD/expires/message.
            first_id = all_pin["items"][0]["id"]
            db.update(first_id, pinned=False)
            after_unpin = db.pinned()
            assert [it["key"] for it in after_unpin["items"]] == ["fact.lease-owner"]
            db.update(first_id, pin_scope="re-pinned")
            re_pin = db.pinned(scope="re-pinned")
            assert len(re_pin["items"]) == 1

            date_batch = {
                "event_id": "evt-py-dates",
                "message": "Alias message with dates",
                "facts": [
                    {
                        "key": "fact.dated",
                        "content": "Scheduled review item",
                        "memory_type": "semantic",
                        "as_of": "2026-12-01",
                        "review_by": "2027-01-15",
                        "expires": "30d",
                        "pin_scope": "dates",
                    }
                ],
            }
            drep = db.commit_deltas(date_batch)
            assert drep["commit_message"] == "Alias message with dates"
            assert len(db.pinned(scope="dates")["items"]) == 1

            # pinned=False + pin_scope rejected
            try:
                db.commit_deltas(
                    {
                        "facts": [
                            {
                                "key": "fact.bad-pin",
                                "content": "bad",
                                "memory_type": "semantic",
                                "pinned": False,
                                "pin_scope": "x",
                            }
                        ]
                    }
                )
                raise AssertionError("expected pinned=False + pin_scope to fail")
            except mnemo_engine.InvalidArgumentError:
                pass


def test_rb028_1_pre_embed_and_brainset_union_policy() -> None:
    if not hasattr(mnemo_engine.Mnemo, "_dev_set_policy"):
        return
    with tempfile.TemporaryDirectory() as tmp:
        primary_path = os.path.join(tmp, "primary.mnemo")
        attached_path = os.path.join(tmp, "attached.mnemo")
        fake_ssn = "123-45-6789"

        # 1. Pre-embed reject & redact: custom Python embedder MUST NEVER receive raw PII!
        seen_texts: list[str] = []

        def spy_embed(texts: list[str]) -> list[list[float]]:
            seen_texts.extend(texts)
            return _deterministic_embed(texts)

        with mnemo_engine.open_with_key(primary_path, _TEST_KEY, dimensions=4) as db:
            db.set_embedder(spy_embed, name="spy-det", dimensions=4, normalize=True)
            db._dev_set_policy(pii="reject")
            try:
                db.remember_text(f"Raw SSN {fake_ssn}", "semantic", key="k.pii")
                raise AssertionError("expected policy reject")
            except mnemo_engine.InvalidArgumentError as err:
                assert fake_ssn not in str(err)
            assert len(seen_texts) == 0, f"embedder was called on rejected PII: {seen_texts}"

            db._dev_set_policy(pii="redact")
            res = db.remember_text(f"Redact SSN {fake_ssn}", "semantic", key="k.red")
            assert len(seen_texts) == 1
            assert fake_ssn not in seen_texts[0]
            assert "[redacted:" in seen_texts[0]
            stored = db.get(res["id"])
            assert fake_ssn not in stored["content"]

            # Put strict reject back on primary for BrainSet :rw union test.
            db._dev_set_policy(pii="reject", ignore=["taxes/**"])
            db.flush()

        with mnemo_engine.open_with_key(attached_path, _TEST_KEY, dimensions=4) as adb:
            adb.flush()

        # 2. BrainSet :rw write to attached brain MUST enforce primary's policy & pre-embed!
        seen_bs: list[str] = []

        def spy_bs_embed(texts: list[str]) -> list[list[float]]:
            seen_bs.extend(texts)
            return _deterministic_embed(texts)

        with mnemo_engine.BrainSet(primary_path, key=_TEST_KEY) as bs:
            bs.attach("extra", attached_path, mode="rw", key=_TEST_KEY)
            bs.set_embedder(spy_bs_embed, name="spy-det", dimensions=4, normalize=True)
            try:
                bs.remember_text(f"Leaked {fake_ssn}", brain="extra", key="k.leak")
                raise AssertionError("expected primary policy to block BrainSet :rw write")
            except mnemo_engine.InvalidArgumentError as err:
                assert fake_ssn not in str(err)
            assert len(seen_bs) == 0, f"BrainSet embedder called on rejected PII: {seen_bs}"

            try:
                bs.remember_text(
                    "Clean text",
                    brain="extra",
                    key="k.ign",
                    refs=["taxes/2026.csv"],
                )
                raise AssertionError("expected primary policy.ignore to block BrainSet :rw ref")
            except mnemo_engine.InvalidArgumentError:
                pass


def test_v0290_thread_search_context() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "v0290.mnemo")
        with mnemo_engine.open_with_key(path, _TEST_KEY, dimensions=4) as db:
            db.set_embedder(_deterministic_embed, name="test-det", dimensions=4, normalize=True)
            db.ingest_thread(
                "th-py-1",
                [
                    {
                        "turn_id": "t0",
                        "role": "user",
                        "content": "Initial topic: blue-green deploy plan.",
                        "timestamp": 1_700_000_000,
                    },
                    {
                        "turn_id": "t1",
                        "role": "tool",
                        "content": "[tool_result ok, 18 bytes]",
                        "timestamp": 1_700_000_010,
                    },
                    {
                        "turn_id": "t2",
                        "role": "assistant",
                        "content": "Confirmed rollback_marker_v0290 ready.",
                        "timestamp": 1_700_000_020,
                    },
                ],
            )
            db.ingest_thread(
                "th-py-2",
                [
                    {
                        "turn_id": "u0",
                        "role": "user",
                        "content": "Other thread rollback_marker_v0290 at seq 0.",
                        "timestamp": 1_700_000_030,
                    }
                ],
            )

            # context_turns=0 omits preceding_context
            hits0 = db.thread_search("rollback_marker_v0290", context_turns=0)
            assert len(hits0) == 2
            assert all("preceding_context" not in h for h in hits0)

            # context_turns=2 skips marker-only t1 and returns t0 for th-py-1,
            # and never bleeds into th-py-2 seq 0.
            hits2 = db.thread_search("rollback_marker_v0290", context_turns=2)
            by_t = {h["thread_id"]: h for h in hits2}
            assert "preceding_context" not in by_t["th-py-2"]
            ctx = by_t["th-py-1"]["preceding_context"]
            assert len(ctx) == 1
            assert ctx[0]["seq"] == 0
            assert ctx[0]["role"] == "user"
            assert "blue-green deploy" in ctx[0]["content"]
            assert len(ctx[0]["content"].encode("utf-8")) <= 200

            # context_turns > 3 rejected
            try:
                db.thread_search("rollback_marker_v0290", context_turns=4)
                raise AssertionError("expected context_turns=4 to fail")
            except mnemo_engine.InvalidArgumentError:
                pass


def run_all() -> None:
    test_langgraph_store_sync_and_segment_boundary()
    test_langgraph_store_async_and_segment_boundary()
    test_mnemo_tools_and_cache()
    test_rb027_provenance_idempotency_redaction_and_brainset()
    test_v0280_commit_pinned_and_policy_parity()
    test_rb028_1_pre_embed_and_brainset_union_policy()
    test_v0290_thread_search_context()
    print("  ok: integrations (LangGraph MnemoStore sync/async + mnemo_tools + MnemoCache + RB-027 + v0.28.0 + RB-028 + v0.29.0)")


if __name__ == "__main__":
    run_all()
