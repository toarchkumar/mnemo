"""End-to-end test of the mnemo Python bindings.

Run after installing the wheel:  python3 test_mnemo.py
Exits non-zero on the first failed assertion.
"""

import os
import tempfile
import time

import mnemo_engine as mnemo

# FMT-9f: new files are v9, which only builds an ANN index at 20K facts
# (`V9_ANN_MIN_FACTS`). The index tests below use small files, so drop the
# threshold with the engine's hidden test override (read at build time).
# Needs a wheel built with `--features dev-hooks` (HOOKS-1): a released
# wheel ignores this switch.
os.environ["MNEMO_DEV_ANN_MIN_FACTS"] = "0"


def test_create_remember_recall():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)

        db.remember("the user likes tea", "semantic", [1.0, 0.0, 0.0, 0.0],
                    importance=0.9, agent_id="assistant",
                    metadata={"topic": "prefs", "confidence": 3})
        db.remember("the user asked for a refund", "episodic",
                    [0.0, 1.0, 0.0, 0.0], agent_id="assistant")
        db.flush()
        assert len(db) == 2, f"expected 2 memories, got {len(db)}"

        hits = db.recall([1.0, 0.0, 0.0, 0.0], top_k=2)
        assert hits, "recall returned nothing"
        assert hits[0]["content"] == "the user likes tea"
        assert "score" in hits[0] and "similarity" in hits[0]
        # metadata round-trips as a nested dict.
        assert hits[0]["metadata"]["topic"] == "prefs"
        assert hits[0]["metadata"]["confidence"] == 3
        db.close()
    print("ok  create / remember / recall / metadata")


def test_persistence_and_reopen():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=3)
        mid = db.remember("persist me", "procedural", [0.5, 0.5, 0.5])
        # PY-1 (2026-11-01): `close()` now releases the OS file lock
        # synchronously — no `del db` dance required to reopen the
        # same path in the same process.
        db.close()

        # Reopen without dimensions — must read them from the file.
        db2 = mnemo.open(path, "pw")
        assert len(db2) == 1
        got = db2.get(mid)
        assert got["content"] == "persist me"
        assert got["memory_type"] == "procedural"
        db2.close()
    print("ok  persistence / reopen / get")


def test_close_releases_lock_and_blocks_further_use():
    """PY-1: close() releases the file lock immediately AND makes further
    method calls raise a clear 'database is closed' error (not silently
    read stale state, not panic)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.remember("x", "semantic", [1.0, 0.0, 0.0, 0.0])
        db.close()

        # Reopen the same path in the same process without del / GC —
        # pre-PY-1 this raised Locked.
        db2 = mnemo.open(path, "pw")
        assert len(db2) == 1
        db2.close()

        # Any method on the first (closed) handle must raise clearly.
        try:
            db.len = db.__len__()  # or any method; `len` is fine
        except RuntimeError as e:
            assert "closed" in str(e), f"wanted 'closed' in error, got {e!r}"
        else:
            raise AssertionError("len() on closed db should have raised RuntimeError")

        # `close()` is idempotent — second call is a no-op.
        db.close()
    print("ok  close releases lock + closed-handle errors + idempotent close")


def test_with_block_releases_lock_on_exit():
    """PY-1: a `with mnemo.open(...) as db:` block's __exit__ releases
    the lock, so immediately reopening the same path succeeds."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        with mnemo.open(path, "pw", dimensions=4) as db:
            db.remember("y", "semantic", [0.0, 1.0, 0.0, 0.0])
        # No `del db` — the `with` exit alone must have released the
        # lock. Pre-PY-1 the lock sat until the next GC pass.
        db2 = mnemo.open(path, "pw")
        assert len(db2) == 1
        db2.close()
    print("ok  with-block exit releases lock")


def test_wrong_passphrase():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        # `mnemo.open(...).close()` flushes but the transient handle
        # holds the exclusive lock until the temp-expression drops.
        # Bind + explicitly `del` so the lock is released before the
        # wrong-passphrase reopen tries to acquire.
        writer = mnemo.open(path, "correct", dimensions=2)
        writer.close()
        del writer
        try:
            mnemo.open(path, "wrong")
            raise AssertionError("wrong passphrase should have failed")
        except RuntimeError:
            pass
    print("ok  wrong passphrase is rejected")


def test_index_and_snapshots():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        with mnemo.open(path, "pw", dimensions=4) as db:
            for i in range(40):
                v = [float(i % 4 == j) for j in range(4)]
                db.remember(f"m{i}", "semantic", v)
            db.flush()
            # v0.19.1 (RB-015.1): the index, read apart from the records.
            assert db.verify_index() == {"status": "none"}

            db.build_index()
            assert db.has_index()
            hits = db.recall([1.0, 0.0, 0.0, 0.0], top_k=5)
            assert len(hits) == 5

            snaps = db.snapshots()
            assert len(snaps) >= 1
            first = snaps[0]["txn_id"]
            # context-manager __exit__ will flush.
        # `with` doesn't unbind the name; `db` still holds the Rust
        # handle (and its exclusive lock) until reassignment or `del`.
        # Force release before the reopen.
        del db
        # Reopen and roll back to the first snapshot.
        db = mnemo.open(path, "pw")
        info = db.restore_to(first)
        assert info["txn_id"] == first
        db.close()
        del db
    print("ok  index / snapshots / restore")


def test_delete_and_stats():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        a = db.remember("keep", "semantic", [1.0, 0.0])
        b = db.remember("drop", "semantic", [0.0, 1.0])
        db.delete(b)
        db.flush()
        # v0.21.0: the delete leaves a tombstone record, which len() and
        # stats() count, as they count messages and tasks.
        assert len(db) == 2
        assert db.kind_counts()["tombstones"] == 1
        try:
            db.get(b)
            raise AssertionError("deleted memory should not be retrievable")
        except RuntimeError:
            pass
        s = db.stats()
        assert s["memories"] == 2 and s["encrypted"] is True
        assert s["dimensions"] == 2
        assert s["recall_mode"] == "exact_resident"
        # v0.13 (INSP-1 step 4): what a restore can reach right now.
        assert s["snapshots_retained"] == s["snapshots"] >= 1
        assert isinstance(s["oldest_restorable_at"], int)
        assert s["snapshot_pinned_bytes"] >= 0
        # v0.12.2 (RB-001.24): metadata can't set engine keys.
        try:
            db.remember("forged", "semantic", [0.0, 1.0],
                        metadata={"_mnemo.kind": "turn", "_mnemo.thread": "t1"})
            raise AssertionError("a _mnemo.* metadata key should be refused")
        except (RuntimeError, ValueError) as e:
            assert "reserved" in str(e), e
        assert len(db) == 2
        db.close()
    print("ok  delete / stats")


def test_export_is_encrypted():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        backup = os.path.join(d, "backup.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        db.remember("plaintext-secret-token", "semantic", [1.0, 0.0])
        db.export_encrypted(backup)
        db.close()

        raw = open(backup, "rb").read()
        assert b"plaintext-secret-token" not in raw, "content leaked unencrypted!"
        # The backup is a valid encrypted database.
        db2 = mnemo.open(backup, "pw")
        assert len(db2) == 1
        db2.close()
    print("ok  export_encrypted produces an opaque, valid copy")


def test_session_lifecycle():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=3)

        sess = db.session("assistant")
        assert sess.agent() == "assistant"
        assert len(sess.id()) > 0
        assert sess.turn_count() == 0

        # Turns can be built three ways; all become working memory.
        sess.add_turn(mnemo.Turn.user("hi", [1.0, 0.0, 0.0]))
        sess.add_turn(mnemo.Turn.assistant("hello", [0.0, 1.0, 0.0]))
        sess.add_turn(mnemo.Turn("system", "be brief", [0.0, 0.0, 1.0]))
        assert sess.turn_count() == 3
        ids = sess.turn_ids()

        # Before close, turns are working memory.
        db.flush()
        assert db.get(ids[0])["memory_type"] == "working"
        assert db.get(ids[0])["metadata"]["role"] == "user"

        # Closing consolidates working -> episodic.
        promoted = sess.close()
        assert promoted == 3, f"expected 3 promoted, got {promoted}"
        for i in ids:
            assert db.get(i)["memory_type"] == "episodic"

        # A closed session rejects further use.
        try:
            sess.add_turn(mnemo.Turn.user("late", [1.0, 0.0, 0.0]))
            raise AssertionError("closed session should reject add_turn")
        except RuntimeError:
            pass
        db.close()
    print("ok  session lifecycle / consolidation")


def test_session_discard_and_context_manager():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)

        # discard() throws turns away.
        s1 = db.session("agent")
        s1.add_turn(mnemo.Turn.user("scratch", [1.0, 0.0]))
        s1.add_turn(mnemo.Turn.user("noise", [0.0, 1.0]))
        removed = s1.discard()
        assert removed == 2
        # v0.21.0: only the two turns' tombstones are left.
        assert len(db) == 2 and db.kind_counts()["tombstones"] == 2

        # The `with` form consolidates on exit.
        with db.session("agent") as s2:
            s2.add_turn(mnemo.Turn.user("keep this", [1.0, 0.0]))
            tid = s2.turn_ids()[0]
        assert db.get(tid)["memory_type"] == "episodic"
        db.close()
    print("ok  session discard / context manager")


def test_session_recall_is_agent_scoped():
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        db.remember("bob-secret", "semantic", [1.0, 0.0], agent_id="bob")
        db.remember("alice-fact", "semantic", [1.0, 0.0], agent_id="alice")
        db.flush()

        sess = db.session("alice")
        hits = sess.recall([1.0, 0.0], top_k=10)
        contents = [h["content"] for h in hits]
        assert "alice-fact" in contents
        assert "bob-secret" not in contents, "another agent's memory leaked"
        sess.close()
        db.close()
    print("ok  session recall is agent-scoped")


# --- PR BP: binding-parity additions (v0.4.1) ---------------------------

def test_memories_and_dimensions():
    """`memories()` enumerates all live entries; `dimensions()` reads
    the vector width without going through `stats()`."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=3)
        assert db.dimensions() == 3
        db.remember("a", "semantic", [1.0, 0.0, 0.0])
        db.remember("b", "episodic", [0.0, 1.0, 0.0])
        db.remember("c", "working", [0.0, 0.0, 1.0])
        db.flush()

        mems = db.memories()
        assert len(mems) == 3
        contents = sorted(m["content"] for m in mems)
        assert contents == ["a", "b", "c"]
        # Round-trip: each dict has the shape memory_to_dict emits.
        assert all("id" in m and "vector" in m for m in mems)
        db.close()
    print("ok  memories() enumerates all live; dimensions() getter")


def test_batched_cache_auto_flush_and_reopen():
    """Under `set_cache_flush_policy('batched')`, the Python binding
    stops auto-flushing per cache_put. Once the engine's max_dirty
    trips, buffered entries become durable and survive reopen."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        db.set_cache_flush_policy("batched", max_dirty=2, max_age_secs=3600)

        # First put: pending, not yet durable if the process died now.
        db.cache_put("llm", "k1", "v1")
        # Second put trips max_dirty=2, auto-flush inside the engine.
        db.cache_put("llm", "k2", "v2")
        # Do NOT call db.flush(); the engine already did it under batched.
        db.close()
        del db

        db2 = mnemo.open(path, "pw")
        assert db2.cache_get("llm", "k1") is not None, "k1 lost after batched auto-flush"
        assert db2.cache_get("llm", "k2") is not None, "k2 lost after batched auto-flush"
        assert db2.cache_get("llm", "k1")["value"] == b"v1"
        assert db2.cache_get("llm", "k2")["value"] == b"v2"
        db2.close()
        del db2
    print("ok  set_cache_flush_policy('batched') + auto-flush + reopen")


def test_batched_cache_uncommitted_is_a_miss():
    """The Phase 1.3 invariant, mirrored from Rust: a batched put
    that never flushed and is lost across reopen surfaces as a miss,
    never as corruption or a stale value."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        db.set_cache_flush_policy("batched", max_dirty=99, max_age_secs=3600)
        # No flush, no close: simulate SIGKILL by dropping the handle
        # while the entry is only in the pending batch.
        db.cache_put("llm", "will-be-lost", "gone")
        del db

        db2 = mnemo.open(path, "pw")
        assert db2.cache_get("llm", "will-be-lost") is None, \
            "unflushed batched entry must be a miss on reopen"
        db2.close()
        del db2
    print("ok  batched uncommitted put -> miss (never corruption)")


def test_cache_budget_evicts_lru():
    """`set_cache_budget` caps a namespace; subsequent puts over the
    cap drop the least-recently-used entries.

    Cache timestamps have SECOND granularity (`memory::now_secs()`).
    Without a sleep, all three puts and the touching get would share
    the same `accessed_at`, and the LRU tiebreak (`min_by_key`) would
    fall back to insertion order — evicting `a` regardless of the
    touch. The `time.sleep(1.1)` below shifts `a`'s access time past
    `b`'s creation time so the eviction picks `b` deterministically."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        # Cap the namespace at 2 entries, plenty of bytes.
        db.set_cache_budget("small", max_entries=2, max_bytes=1024 * 1024)
        db.cache_put("small", "a", "aaa")
        db.cache_put("small", "b", "bbb")
        # Advance past the shared-second so the following get bumps
        # `a`'s accessed_at into a strictly-later second than `b`.
        time.sleep(1.1)
        assert db.cache_get("small", "a") is not None
        # A third put should evict `b` (now the true LRU).
        db.cache_put("small", "c", "ccc")

        assert db.cache_get("small", "a") is not None, "a is MRU; should survive"
        assert db.cache_get("small", "c") is not None, "c was just put; should be present"
        assert db.cache_get("small", "b") is None, "b was LRU; should have been evicted"
        stats = db.cache_stats("small")
        assert stats["entries"] == 2
        assert stats["evictions"] >= 1
        db.close()
    print("ok  set_cache_budget + LRU eviction")


def test_rekey_and_reopen_with_new_passphrase():
    """`rekey` re-wraps the DEK; the old passphrase stops working,
    the new one opens the same content unchanged."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "old-pw", dimensions=2)
        db.remember("survive-rekey", "semantic", [1.0, 0.0])
        db.flush()
        # `fast=True` keeps this test cheap — production callers omit it.
        db.rekey("new-pw", fast=True)
        db.close()
        del db

        # Old passphrase must be rejected.
        try:
            mnemo.open(path, "old-pw")
            raise AssertionError("old passphrase should have been rejected after rekey")
        except RuntimeError:
            pass

        # New passphrase opens; content is intact.
        db2 = mnemo.open(path, "new-pw")
        assert len(db2) == 1
        assert db2.memories()[0]["content"] == "survive-rekey"
        db2.close()
        del db2
    print("ok  rekey + reopen with new passphrase; old is rejected")


_REKEY_CLEANUP_UNDER_W_ERROR = r"""
import sys, warnings
import mnemo_engine as mnemo
path = sys.argv[1]
caught = []
sys.unraisablehook = lambda u: caught.append(u.exc_type)
assert warnings.filters[0][0] == "error", warnings.filters[0]
db = mnemo.open(path, "old-pw", dimensions=2)
db.remember("survive-rekey", "semantic", [1.0, 0.0])
db.flush()
mnemo._dev_set_writes_until_fail(2)
try:
    db.rekey("new-pw", fast=True)
finally:
    mnemo._dev_set_writes_until_fail(-1)
db.close()
assert caught == [RuntimeWarning], caught
print("returned")
"""


def test_rekey_cleanup_warning_never_fails_the_call():
    """RB-005.3: a rekey whose cleanup is cut short has still succeeded,
    so it warns, and under `-W error` the warning goes to
    `sys.unraisablehook` instead of raising. The failpoint (test wheel
    only) fails the third write, the first cleanup step after the new
    header is on disk (`mnemo/tests/rekey_cut.rs`)."""
    import subprocess
    import sys
    import warnings
    assert hasattr(mnemo, "_dev_set_writes_until_fail"), "build the test wheel with --features dev-hooks"
    with tempfile.TemporaryDirectory() as d:
        # As a plain warning.
        path = os.path.join(d, "w.mnemo")
        db = mnemo.open(path, "old-pw", dimensions=2)
        db.remember("survive-rekey", "semantic", [1.0, 0.0])
        db.flush()
        mnemo._dev_set_writes_until_fail(2)
        try:
            with warnings.catch_warnings(record=True) as seen:
                warnings.simplefilter("always")
                db.rekey("new-pw", fast=True)
        finally:
            mnemo._dev_set_writes_until_fail(-1)
        # REKEY-2 (RB-005.3): the same report without the warning.
        left = db.rekey_cleanup_error()
        assert left and "injected crash" in left, left
        db.close()
        kinds = [w.category for w in seen]
        assert kinds == [RuntimeWarning], kinds
        assert "rekey succeeded" in str(seen[0].message), seen[0].message

        # A clean rekey resets it; a shared handle has it too.
        path = os.path.join(d, "c.mnemo")
        db = mnemo.open(path, "old-pw", dimensions=2)
        db.remember("clean", "semantic", [1.0, 0.0])
        assert db.rekey_cleanup_error() is None
        db.rekey("new-pw", fast=True)
        assert db.rekey_cleanup_error() is None
        db.close()
        s = mnemo.open(path, "new-pw", shared=True)
        assert s.rekey_cleanup_error() is None
        mnemo._dev_set_writes_until_fail(2)
        try:
            with warnings.catch_warnings(record=True):
                warnings.simplefilter("always")
                s.rekey("third-pw", fast=True)
        finally:
            mnemo._dev_set_writes_until_fail(-1)
        assert s.rekey_cleanup_error(), "the shared handle reports it too"
        s.close()

        # Under `-W error`, in a fresh interpreter.
        path = os.path.join(d, "e.mnemo")
        r = subprocess.run(
            [sys.executable, "-W", "error", "-c", _REKEY_CLEANUP_UNDER_W_ERROR, path],
            capture_output=True, text=True,
        )
        assert r.returncode == 0 and r.stdout.strip() == "returned", (r.returncode, r.stdout, r.stderr)

        # Both rekeys took effect: the new passphrase opens, the old one doesn't.
        for p in (os.path.join(d, "w.mnemo"), path):
            try:
                mnemo.open(p, "old-pw")
                raise AssertionError("old passphrase should have been rejected after rekey")
            except mnemo.WrongPassphraseError:
                pass
            db2 = mnemo.open(p, "new-pw")
            assert db2.memories()[0]["content"] == "survive-rekey"
            db2.close()
    print("ok  rekey: a cleanup warning never fails the call, even under -W error (RB-005.3)")


def _fake_embedder(dims=4):
    """A tiny deterministic in-test embedder: hashes a string onto one
    axis and emits a unit spike there. Deps-free so this test file still
    runs in a bare `maturin develop` venv."""
    def embed(texts):
        out = []
        for t in texts:
            axis = (sum(bytearray(t.encode("utf-8"))) % dims)
            v = [0.0] * dims
            v[axis] = 1.0
            out.append(v)
        return out
    return embed


def test_set_embedder_and_text_round_trip():
    """set_embedder → remember_text → recall_text brings the right
    memory back, through the deterministic fake embedder."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4, normalize=True)

        db.remember_text("alpha", "semantic")
        db.remember_text("beta", "episodic")
        db.flush()

        hits = db.recall_text("alpha", top_k=2)
        assert hits, "recall_text returned nothing"
        assert hits[0]["content"] == "alpha", f"got {hits[0]['content']}"
        db.close()
    print("ok  set_embedder + remember_text + recall_text round-trip")


def test_set_embedder_dim_mismatch_rejected():
    """Registering an embedder whose declared dimensions don't match
    the database's width raises RuntimeError."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        try:
            db.set_embedder(_fake_embedder(8), name="wrong", dimensions=8, normalize=True)
            raise AssertionError("expected RuntimeError on dim mismatch")
        except RuntimeError as e:
            assert "dimension mismatch" in str(e), f"got {e}"
        db.close()
    print("ok  set_embedder dim-mismatch rejected")


def test_set_embedder_identity_mismatch_rejected_after_reopen():
    """First handle registers 'MiniLM'; manifest absorbs the identity.
    A second handle registering a different name under the same
    dimensions is rejected loudly."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.insert_default_manifest()
        db.flush()
        db.set_embedder(_fake_embedder(4), name="MiniLM", dimensions=4, normalize=True)
        db.close()
        del db

        db2 = mnemo.open(path, "pw")
        try:
            db2.set_embedder(_fake_embedder(4), name="bge", dimensions=4, normalize=True)
            raise AssertionError("expected identity mismatch")
        except RuntimeError as e:
            assert "embedder identity mismatch" in str(e), f"got {e}"
        # Same identity round-trips.
        db2.set_embedder(_fake_embedder(4), name="MiniLM", dimensions=4, normalize=True)
        db2.close()
        del db2
    print("ok  set_embedder identity-mismatch rejected across reopen")



def test_set_embedder_identity_checked_without_a_manifest():
    """EMBED-ID-1: a file with no manifest records the first embedder too,
    and refuses another identity of the same width after a reopen. The
    record isn't a memory."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "plain.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.set_embedder(_fake_embedder(4), name="model-r1", dimensions=4, normalize=True)
        db.remember("one memory", "semantic", [1.0, 0.0, 0.0, 0.0])
        db.close()
        del db

        db2 = mnemo.open(path, "pw")
        try:
            db2.set_embedder(_fake_embedder(4), name="model-r2", dimensions=4, normalize=True)
            raise AssertionError("expected identity mismatch")
        except RuntimeError as e:
            assert "embedder identity mismatch" in str(e), f"got {e}"
            assert "model-r1" in str(e) and "model-r2" in str(e), f"got {e}"
        db2.set_embedder(_fake_embedder(4), name="model-r1", dimensions=4, normalize=True)
        assert len(db2) == 1, len(db2)
        db2.close()
        del db2
    print("ok  set_embedder identity checked without a manifest")

def test_set_embedder_on_read_only_handle_adopts_without_write():
    """Reader opened via `read_only=True` can still register an
    embedder and drive `recall_text` (PR 10a.1 Bug 2 fix: `set_embedder`
    used to return `ReadOnly` before the dim/manifest checks ran)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "ro.mnemo")
        # Writer: seed the file with the nested manifest + a text memory.
        db = mnemo.open(path, "pw", dimensions=4)
        db.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4, normalize=True)
        db.remember_text("delta", "semantic")
        db.flush()
        db.close()
        del db

        # Reader: register embedder (no write), run recall_text.
        # `track_access=False` is required — the default `True` dirties
        # the catalog on hit, which `ReadOnly` refuses. That's the
        # Phase 1.1 contract, orthogonal to the Bug 2 fix.
        r = mnemo.open(path, "pw", read_only=True)
        r.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4, normalize=True)
        hits = r.recall_text("delta", top_k=1, track_access=False)
        assert hits, "recall_text on read-only handle returned nothing"
        assert hits[0]["content"] == "delta"
        # PR 10a.2: `close()` on a read-only handle is now a no-op
        # (delegates to `Mnemo::close`, which short-circuits read-only).
        r.close()
        del r
    print("ok  set_embedder on read-only handle + recall_text works")


def test_read_only_with_block_and_close_are_noops():
    """PR 10a.2: `close()` and `__exit__` delegate to the Rust core's
    `close()`, which short-circuits read-only handles. The historic
    binding called `flush()` directly, which errored. Covers:
      1. `with mnemo.open(..., read_only=True)` exits cleanly.
      2. `db.close()` on a read-only handle returns without raising.
      3. `db.export_encrypted(dest)` on a read-only handle works (no
         flush required; the file is already fully durable)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "ro.mnemo")
        # Seed a database so we have something to open read-only.
        writer = mnemo.open(path, "pw", dimensions=2)
        writer.remember("hello", "semantic", [1.0, 0.0])
        writer.flush()
        writer.close()
        del writer

        # 1. with-block: __exit__ must not raise on a read-only handle.
        with mnemo.open(path, "pw", read_only=True) as r:
            assert len(r) == 1
        # 2. Explicit close(): no-op on read-only, no exception.
        r2 = mnemo.open(path, "pw", read_only=True)
        r2.close()  # Was: RuntimeError before PR 10a.2.
        del r2
        # 3. export_encrypted on read-only.
        r3 = mnemo.open(path, "pw", read_only=True)
        backup = os.path.join(d, "ro-backup.mnemo")
        r3.export_encrypted(backup)
        del r3
        # Backup is a valid encrypted database.
        with mnemo.open(backup, "pw") as b:
            assert len(b) == 1
    print("ok  read-only close() / __exit__ / export_encrypted no longer raise")


def test_remember_rejects_zero_vector():
    """`remember` refuses an all-zero vector (Phase 3 PR 10a breaking
    change). Scaffold manifest uses a sentinel spike so it still
    inserts."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=3)
        try:
            db.remember("empty", "semantic", [0.0, 0.0, 0.0])
            raise AssertionError("expected RuntimeError on all-zero vector")
        except RuntimeError as e:
            assert "all-zero vector" in str(e), f"got {e}"
        # A single non-zero still works.
        db.remember("ok", "semantic", [1.0, 0.0, 0.0])
        db.close()
    print("ok  remember rejects all-zero vector")


def test_compact_file_module_fn():
    """Module-level `mnemo.compact_file(path, passphrase)` rewrites the
    file, dropping tombstones. Returns `{before, after}`."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        keep = db.remember("keep", "semantic", [1.0, 0.0])
        drop = db.remember("drop", "semantic", [0.0, 1.0])
        db.delete(drop)
        db.flush()
        assert len(db) == 2  # keep and the delete's tombstone (v0.21.0)
        db.close()
        del db

        report = mnemo.compact_file(path, "pw")
        assert report["before"] == 2, f"compact 'before' should count live only: {report}"
        assert report["after"] == 2
        assert isinstance(report["before"], int)
        assert isinstance(report["after"], int)

        # File still opens; the surviving memory is intact.
        db2 = mnemo.open(path, "pw")
        assert len(db2) == 2
        assert db2.get(keep)["content"] == "keep"
        db2.close()
        del db2
    print("ok  mnemo.compact_file(path, pp) -> {before, after}")


def test_compact_file_with_key():
    """v0.13.1 (RB-003.6): `mnemo.compact_file_with_key(path, key)` is
    `compact_file` for a raw-key file, under the same key."""
    key = mnemo.generate_key()
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "k.mnemo")
        db = mnemo.open_with_key(path, key, dimensions=2)
        keep = db.remember("keep", "semantic", [1.0, 0.0])
        drop = db.remember("drop", "semantic", [0.0, 1.0])
        db.delete(drop)
        db.close()
        del db
        report = mnemo.compact_file_with_key(path, key)
        assert report["before"] == 2 and report["after"] == 2, report
        db = mnemo.open_with_key(path, key)
        assert len(db) == 2 and db.get(keep)["content"] == "keep"
        db.close()
        try:
            mnemo.compact_file_with_key(path, b"short")
            raise AssertionError("a short key should be refused")
        except ValueError as e:
            assert "32 bytes" in str(e), e
    print("ok  mnemo.compact_file_with_key(path, key)")


def test_merge_files():
    """v0.21.0 (13.7): `mnemo.merge_files(a, b, out, passphrase=...)` merges
    two diverged copies of one brain into a new file and returns the
    report; a refused merge raises `InvalidArgumentError` with the reason."""
    import shutil
    with tempfile.TemporaryDirectory() as d:
        base, a, b, out = (os.path.join(d, n) for n in ("base.mnemo", "a.mnemo", "b.mnemo", "out.mnemo"))
        db = mnemo.open(base, "pw", dimensions=2)
        gone = db.remember("forgotten in b", "semantic", [1.0, 0.5])
        db.close()
        del db
        shutil.copy(base, a)
        shutil.copy(base, b)
        db = mnemo.open(a, "pw")
        xa = db.remember("written in a", "semantic", [1.0, 0.0])
        db.close()
        del db
        db = mnemo.open(b, "pw")
        xb = db.remember("written in b", "semantic", [0.0, 1.0])
        db.delete(gone)
        db.close()
        del db
        r = mnemo.merge_files(a, b, out, passphrase="pw")
        # b's delete left a tombstone, which only b holds.
        assert r["a_only"] == [xa] and xb in r["b_only"] and len(r["b_only"]) == 2, r
        assert r["removed"] == [gone], r
        assert r["conflicts"] == {} and r["conflict_ids"] == [], r
        assert len(r["lead_ms"]) == 2 and len(r["hlc_since"]) == 2, r
        assert r["older_deletes"] == 0 and r["settled"] == [], r
        assert r["conflict_labels"] == {} and len(r["local"]) == 2, r
        db = mnemo.open(out, "pw")
        assert db.get(xa)["content"] == "written in a"
        assert db.get(xb)["content"] == "written in b"
        db.close()
        del db
        try:
            mnemo.merge_files(a, b, out, passphrase="pw")
            raise AssertionError("an existing output should be refused")
        except mnemo.InvalidArgumentError as e:
            assert "already exists" in str(e), e
        try:
            mnemo.merge_files(a, b, os.path.join(d, "x.mnemo"))
            raise AssertionError("a merge needs a's secret")
        except ValueError as e:
            assert "passphrase" in str(e), e
    print("ok  mnemo.merge_files(a, b, out, passphrase=...)")


def test_rekey_to_a_passphrase_gets_full_kdf_parameters():
    """12.3 (the keys note, section 1, rule 1): a rekey to a passphrase never
    keeps the raw-key parameters of a file made with a key, on a plain or a
    shared handle. The header's memory cost is at bytes 74..78."""
    import struct

    def m_cost(path):
        with open(path, "rb") as f:
            return struct.unpack_from("<I", f.read(128), 74)[0]

    key = mnemo.generate_key()
    with tempfile.TemporaryDirectory() as d:
        plain = os.path.join(d, "plain.mnemo")
        db = mnemo.open_with_key(plain, key, dimensions=2)
        db.remember("kept", "semantic", [1.0, 0.0])
        assert m_cost(plain) < 512, m_cost(plain)
        db.rekey("a passphrase a person chose")
        db.close()
        del db
        assert m_cost(plain) >= 19456, m_cost(plain)
        db = mnemo.open(plain, "a passphrase a person chose")
        assert len(db) == 1 and db.notices() == []
        db.close()
        del db

        shared = os.path.join(d, "shared.mnemo")
        db = mnemo.open_with_key(shared, key, dimensions=2)
        db.close()
        del db
        s = mnemo.open_with_key(shared, key, shared=True)
        s.rekey("another passphrase")
        s.close()
        del s
        assert m_cost(shared) >= 19456, m_cost(shared)
    print("ok  rekey to a passphrase gets full KDF parameters (plain and shared)")


def test_open_without_a_passphrase_uses_the_key_sources():
    """12.3 step 2: `mnemo.open(path)` with no passphrase finds the secret by
    the file's kind: a key brain from the key store (the test store, a
    dev-hooks wheel's `MNEMO_DEV_KEYSTORE`) and a passphrase brain from
    `MNEMO_PASSPHRASE`, in one process. Plain, read-only and shared opens."""
    import warnings
    saved = {k: os.environ.get(k) for k in ("MNEMO_DEV_KEYSTORE", "MNEMO_PASSPHRASE", "MNEMO_KEY")}
    try:
        with tempfile.TemporaryDirectory() as d:
            store = os.path.join(d, "store")
            os.mkdir(store)
            key_brain = os.path.join(d, "project.mnemo")
            key = mnemo.generate_key()
            db = mnemo.open_with_key(key_brain, key, dimensions=2)
            db.remember("project fact", "semantic", [1.0, 0.0])
            db.close()
            del db
            with open(key_brain, "rb") as f:
                salt = f.read(102)[86:102]
            with open(os.path.join(store, salt.hex()), "w") as f:
                f.write("key:" + key.hex())

            pp_brain = os.path.join(d, "personal.mnemo")
            db = mnemo.open(pp_brain, "personal passphrase", dimensions=2)
            db.remember("personal fact", "semantic", [0.0, 1.0])
            db.close()
            del db

            os.environ["MNEMO_DEV_KEYSTORE"] = store
            os.environ["MNEMO_PASSPHRASE"] = "personal passphrase"
            os.environ.pop("MNEMO_KEY", None)
            with warnings.catch_warnings(record=True) as w:
                warnings.simplefilter("always")
                a = mnemo.open(key_brain)
            assert any("skipped" in str(x.message) for x in w), [str(x.message) for x in w]
            b = mnemo.open(pp_brain)
            assert a.memories()[0]["content"] == "project fact"
            assert b.memories()[0]["content"] == "personal fact"
            a.close()
            b.close()
            del a, b
            r = mnemo.open(key_brain, read_only=True)
            assert len(r) == 1
            r.close()
            del r
            s = mnemo.open(key_brain, shared=True)
            assert len(s) == 1
            s.close()
            del s

            # A missing file, and no source of any kind.
            try:
                mnemo.open(os.path.join(d, "missing.mnemo"))
                raise AssertionError("a missing file should be refused")
            except ValueError as e:
                assert "mnemo init" in str(e), e
            os.environ.pop("MNEMO_DEV_KEYSTORE")
            os.environ.pop("MNEMO_PASSPHRASE")
            try:
                mnemo.open(key_brain)
                raise AssertionError("no source should be refused")
            except ValueError as e:
                assert "no secret" in str(e), e
    finally:
        for k, v in saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
    print("ok  open(path) with no passphrase: a key brain and a passphrase brain in one process")


def test_exception_types():
    """v0.13.1 (RB-003.8 item 3): each engine error has its own type, all
    under `mnemo.MnemoError`, which is a `RuntimeError`."""
    import shutil
    here = os.path.dirname(os.path.abspath(__file__))
    v8 = os.path.join(here, "..", "mnemo", "tests", "fixtures", "v8")

    def raises(kind, fn):
        try:
            fn()
        except kind as e:
            assert isinstance(e, mnemo.MnemoError), type(e)
            assert isinstance(e, RuntimeError), type(e)
            return e
        raise AssertionError(f"expected {kind.__name__}")

    assert issubclass(mnemo.MnemoError, RuntimeError)
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=2)
        gone = db.remember("gone", "semantic", [1.0, 0.0])
        db.delete(gone)
        raises(mnemo.NotFoundError, lambda: db.get(gone))
        raises(mnemo.InvalidArgumentError, lambda: db.remember("z", "semantic", [0.0, 0.0]))
        raises(mnemo.DimensionMismatchError,
               lambda: db.remember("w", "semantic", [1.0, 0.0, 0.0]))
        db.set_embedder(_fake_embedder(2), name="model-a", dimensions=2, normalize=True)
        raises(mnemo.LockedError, lambda: mnemo.open(path, "pw"))
        db.close()
        del db
        raises(mnemo.WrongPassphraseError, lambda: mnemo.open(path, "nope"))
        db = mnemo.open(path, "pw")
        e = raises(mnemo.EmbedderMismatchError,
                   lambda: db.set_embedder(_fake_embedder(2), name="model-b",
                                          dimensions=2, normalize=True))
        assert str(e).startswith("embedder identity mismatch"), e
        db.close()
        del db
        ro = mnemo.open(path, "pw", read_only=True)
        raises(mnemo.ReadOnlyError, lambda: ro.remember("x", "semantic", [1.0, 0.0]))
        ro.close()
        del ro

        junk = os.path.join(d, "junk.mnemo")
        with open(junk, "wb") as f:
            f.write(b"\x07" * 16384)
        raises(mnemo.NotAMnemoFileError, lambda: mnemo.open(junk, "pw"))

        old = os.path.join(d, "v8.mnemo")
        shutil.copy(os.path.join(v8, "v8_passphrase.mnemo"), old)
        e = raises(mnemo.FormatTooOldError, lambda: mnemo.open(old, "v8-fixture-passphrase"))
        assert "mnemo compact" in str(e), e
        mnemo.open(old, "v8-fixture-passphrase", read_only=True).close()

        pending = os.path.join(d, "pending.mnemo")
        shutil.copy(os.path.join(v8, "v8_pending_wal.mnemo"), pending)
        raises(mnemo.NeedsWriteOpenError,
               lambda: mnemo.open(pending, "v8-fixture-passphrase", read_only=True))
    print("ok  exception types (MnemoError and its subclasses)")


def test_recall_accepts_n_probe_n_rerank_overrides():
    """PR ANN-1: Python callers can tune the ANN index per query.

    Before ANN-1, `n_probe` and `n_rerank` were only accessible from
    Rust (`RecallRequest::n_probe/n_rerank`) and the CLI — Python users
    had no handle on the index tuning dials at all. Both `recall` and
    `recall_text` take them now, and `None` means "use what the index
    was built with" (the ANN-1 auto-formulas).
    """
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        with mnemo.open(path, "pw", dimensions=4) as db:
            # 40 one-hot vectors across 4 axes — enough that an index
            # has partitions and PQ codes to work with.
            for i in range(40):
                v = [float(i % 4 == j) for j in range(4)]
                db.remember(f"m{i}", "semantic", v)
            db.flush()
            db.build_index()
            assert db.has_index()

            query = [1.0, 0.0, 0.0, 0.0]

            # None / omitted (default) — uses the index's own n_probe /
            # n_rerank. Baseline that the explicit calls below are
            # compared against.
            default_hits = db.recall(query, top_k=5)
            assert len(default_hits) == 5

            # Explicit override: tiny shortlist. The call must succeed
            # and return at most top_k results. Correctness is tested
            # by the Rust-side ANN tests; here we're just confirming
            # the kwargs plumb through without raising or being
            # silently ignored.
            tight = db.recall(query, top_k=5, n_probe=1, n_rerank=5)
            assert len(tight) <= 5

            # Explicit override: generous shortlist. Same contract.
            wide = db.recall(query, top_k=5, n_probe=10, n_rerank=100)
            assert len(wide) == 5

            # `recall_text` takes the same kwargs. Need an embedder
            # registered first — a trivial identity-ish one is fine
            # for the plumbing test.
            def _canned(texts):
                # One hot vector per text (same shape as the corpus).
                return [[1.0, 0.0, 0.0, 0.0] for _ in texts]

            db.set_embedder(_canned, name="test-canned", dimensions=4, normalize=False)
            text_hits = db.recall_text(
                "anything", top_k=3, n_probe=2, n_rerank=20
            )
            assert len(text_hits) <= 3
        del db
    print("ok  recall / recall_text accept n_probe + n_rerank")


def test_session_methods_fail_cleanly_after_db_close():
    """PY-1 (R-001.11): a Session borrows the Mnemo it was opened
    from. If the user closes the db while the session is still open,
    the session's methods must surface a clean 'database is closed'
    error (via the closed-aware core_mut() accessor), not panic or
    silently succeed on stale state."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        session = db.session("agent")
        db.close()

        for op, call in [
            ("add_turn", lambda: session.add_turn(mnemo.Turn(
                role="user", content="hi", vector=[1.0, 0.0, 0.0, 0.0]))),
            ("recall", lambda: session.recall([1.0, 0.0, 0.0, 0.0])),
            ("close", lambda: session.close()),
        ]:
            try:
                call()
            except RuntimeError as e:
                assert "closed" in str(e), f"{op}: wanted 'closed', got {e!r}"
            else:
                raise AssertionError(
                    f"session.{op}() after db.close() should have raised RuntimeError"
                )
    print("ok  session methods raise cleanly after db.close()")


def test_embedder_callback_can_reenter_db_without_already_borrowed():
    """PY-1 (R-001.11): the Python embedder callback runs *after* we
    drop the borrow on the Rust core (by cloning the embedder Arc under
    a short borrow), so a callback that touches `db` itself doesn't
    hit PyO3's 'Already borrowed' panic. Pre-PY-1 the borrow spanned
    the callback, so the first `db.dimensions()` from inside the
    embedder deadlocked or panicked."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        with mnemo.open(path, "pw", dimensions=4) as db:
            saw_dims = {}

            def reentrant_embedder(texts):
                # Re-enter the Mnemo mid-callback — pre-PY-1 crash shape.
                saw_dims["dims"] = db.dimensions()
                return [[1.0, 0.0, 0.0, 0.0] for _ in texts]

            db.set_embedder(reentrant_embedder, name="re", dimensions=4,
                            normalize=False)
            db.insert_default_manifest()
            db.flush()
            # Drive the embedder once.
            db.remember_text("hello", "semantic")
            assert saw_dims["dims"] == 4
    print("ok  embedder callback can re-enter db.dimensions()")


def test_background_thread_makes_progress_during_long_flush():
    """PY-1 (R-001.11): heavy calls release the GIL. A background
    Python thread must make progress while the main thread is in a
    blocking recall / flush / verify. We measure "progress" by having
    the thread tick a counter in a tight Python loop and assert its
    tick count rises during the main thread's heavy call.

    We warm up the ticker first and snapshot its count *immediately
    before* calling the heavy op, so the assertion is "ticks rose
    during the heavy call", not "ticks > 0 at any point" — which
    would pass trivially from the ticker's own startup.

    The threshold is deliberately generous (>= 2 extra ticks during
    the blocking call) — the point is "any Python thread ran at all
    during the blocking call", which pre-PY-1 was zero because the
    GIL stayed pinned."""
    import threading
    import time as _time

    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=64)
        # Seed enough records that `verify()` takes tens of ms even on
        # a hardware-AES M1 Pro. 2000 records × 64-dim f32 vectors
        # ~= 2000 × ~500B = ~1 MB of record bodies; `verify()`
        # decrypts every one of them.
        for i in range(2000):
            v = [float((i + k) % 17 + 1) for k in range(64)]
            db.remember(f"m{i}", "semantic", v)
        db.flush()

        ticks = [0]
        stop = threading.Event()

        def ticker():
            while not stop.is_set():
                ticks[0] += 1
                # Yield the GIL frequently so the ticker races the
                # main thread fairly during the blocking call.
                _time.sleep(0.0001)

        t = threading.Thread(target=ticker)
        t.start()
        # Warm up: let the ticker get going before we start timing.
        _time.sleep(0.02)
        before = ticks[0]
        try:
            db.verify()  # heavy call; releases GIL on PY-1
        finally:
            stop.set()
            t.join()
        after_verify = ticks[0]
        during = after_verify - before

        db.close()
        assert during >= 2, (
            f"background thread made no progress during verify() — "
            f"GIL was held (before={before}, after={after_verify}, "
            f"during={during})"
        )
    print(f"ok  background thread ticked {during} times during blocking call")


def test_mnemo_alias_is_as_import_only_and_wheel_ships_no_mnemo_package():
    """NAME-1 (Option A, 2026-11-05 Planner DECISION): the v0.7.0
    rename **drops** the `import mnemo` alias instead of shipping it
    as a pure-Python shim alongside the extension. Rationale: while
    our wheel wrote a top-level `mnemo/` package, it still silently
    clobbered (or was clobbered by) PyPI `mnemo-db` and the old
    `mnemo` 0.0.2 — exactly the collision NAME-1 exists to end.
    Users migrate with one edit: `import mnemo_engine as mnemo`.

    This test enforces both halves of that decision:

    (a) `import mnemo_engine as mnemo` works end-to-end — same
        objects as the direct `import mnemo_engine`, full public
        API surface exposed under the local alias.
    (b) The installed wheel ships **no** top-level `mnemo` package,
        checked against `importlib.metadata.files("mnemo-engine")`.
        This is robust even when some other `mnemo` package happens
        to be installed in the same environment; it also guards
        against the alias accidentally sneaking back in via a
        `[tool.maturin] python-packages = ["mnemo"]` setting at some
        future refactor."""
    # Part (a): `import mnemo_engine as mnemo` is the recommended
    # drop-in — same objects as the direct form, full public API.
    import mnemo_engine as mnemo
    import mnemo_engine as direct
    for name in ("Mnemo", "Session", "Turn", "open", "compact_file",
                 "build_info", "__version__"):
        assert hasattr(mnemo, name), (
            f"`import mnemo_engine as mnemo` missing public name `{name}`"
        )
        assert getattr(mnemo, name) is getattr(direct, name), (
            f"`as` alias should be the same object as the direct import "
            f"for `{name}`"
        )

    # Part (b): our wheel must ship no `mnemo/` top-level package.
    # `importlib.metadata.files` gives the paths the wheel installed
    # under site-packages; any entry at `mnemo/...` would mean the
    # alias snuck back in (or we picked up an unrelated wheel).
    import importlib.metadata
    import pathlib
    files = importlib.metadata.files("mnemo-engine") or []
    mnemo_owned = [
        str(pathlib.PurePath(str(f))) for f in files
        if pathlib.PurePath(str(f)).parts[:1] == ("mnemo",)
    ]
    assert not mnemo_owned, (
        f"mnemo-engine wheel shipped files under `mnemo/`, which would "
        f"clash with mnemo-db and the old mnemo PyPI package — the exact "
        f"collision NAME-1 exists to end. Offending paths: {mnemo_owned}"
    )
    print(
        "ok  `import mnemo_engine as mnemo` works + wheel ships no `mnemo/` "
        "package (NAME-1 Option A)"
    )


def test_rebuild_index_reclusters_under_current_defaults():
    """BP.1: `db.rebuild_index()` re-runs `build_index_with(IndexConfig::
    default())`, so an index built under old defaults picks up the
    current auto-formulas (ANN-1.1: `pq_subspaces = dims/4` etc).
    Before BP.1 Python had no such method — the v0.6.0 CHANGELOG
    promised it but called it raised `AttributeError`.
    """
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "r.mnemo")
        with mnemo.open(path, "pw", dimensions=4) as db:
            # Seed enough vectors to actually have an ANN index.
            for i in range(40):
                v = [float((i + k) % 7 + 1) for k in range(4)]
                db.remember(f"m{i}", "semantic", v)
            db.flush()
            db.build_index()
            db.flush()
            # Rebuild should succeed and leave the index in place.
            db.rebuild_index()
            db.flush()
            assert db.has_index(), "rebuild must leave an index behind"
            assert len(db) == 40, "rebuild must not drop memories"
    print("ok  db.rebuild_index() runs + persists")


def test_history_default_slot_matches_remember_default_slot():
    """v0.8.1 bugfix (lane A): `remember(key=K)` with no explicit
    agent writes to the default agent's private slot; `history(K)`
    with no arguments must walk that same slot — pre-v0.8.1 it
    walked the shared slot by accident and returned []."""
    import tempfile, os
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "hist.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        try:
            r1 = db.remember(
                "v1", "semantic", [1.0, 0.0, 0.0, 0.0], key="release"
            )
            r2 = db.remember(
                "v2", "semantic", [0.0, 1.0, 0.0, 0.0], key="release"
            )
            assert isinstance(r1, dict) and r1["outcome"] == "added"
            assert isinstance(r2, dict) and r2["outcome"] == "superseded"

            # The common-case call: no agent_id, no shared.
            chain = db.history("release")
            assert len(chain) == 2, (
                f"history('release') should return the private chain "
                f"(2 entries); got {len(chain)}"
            )
            assert chain[0]["content"] == "v2"
            assert chain[0]["state"] == "live"
            assert chain[1]["content"] == "v1"
            assert chain[1]["state"] == "superseded"

            # Shared slot is empty (we only wrote private).
            shared = db.history("release", shared=True)
            assert shared == [], f"shared slot should be empty, got {shared}"

            # Named-agent lookup is also independent.
            alice = db.history("release", agent_id="alice")
            assert alice == [], f"'alice' slot should be empty, got {alice}"

            # `shared=True` with `agent_id=...` is rejected.
            try:
                db.history("release", agent_id="alice", shared=True)
            except ValueError as e:
                assert "mutually exclusive" in str(e)
            else:
                raise AssertionError("expected ValueError on shared+agent_id")
        finally:
            db.close()

    print("ok  history default slot matches remember default slot (v0.8.1 bugfix)")


def test_thread_start_and_essence_continuation():
    """Phase 12.7c: thread_start links threads; essence(scope=new) pulls prev."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "cont.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        try:
            # Prev thread: an open item, a next item, and a milestone.
            db.essence_add("open", "finish 12.7c", thread="t1")
            db.essence_add("next", "release v0.9.0", thread="t1")
            db.essence_append("first milestone", thread="t1")

            link_id = db.thread_start("t2", "t1")
            assert isinstance(link_id, str) and len(link_id) == 26, \
                f"thread_start should return a ULID string; got {link_id!r}"

            db.essence_add("intent", "pick up where t1 left off", thread="t2")
            rendered = db.essence(thread="t2", budget=4096)
            assert "continued from" in rendered, \
                f"missing continuation prelude:\n{rendered}"
            assert "finish 12.7c" in rendered, \
                f"prev open missing:\n{rendered}"
            assert "release v0.9.0" in rendered, \
                f"prev next missing:\n{rendered}"
            assert "first milestone" in rendered, \
                f"prev timeline missing:\n{rendered}"
            assert "pick up where t1 left off" in rendered, \
                f"new intent missing:\n{rendered}"
        finally:
            db.close()
    print("ok  thread_start + essence continuation (12.7c)")


def test_commit_deltas_end_to_end():
    """Phase 12.7c: commit_deltas applies facts + essence + turns atomically."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "batch.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        try:
            db.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4,
                            normalize=True)
            report = db.commit_deltas({
                "facts": [{
                    "content": "fact-a",
                    "memory_type": "semantic",
                    "vector": [1.0, 0.0, 0.0, 0.0],
                    "importance": 0.8,
                }],
                "essence_ops": [{
                    "kind": "add",
                    "thread": "tA",
                    "section": "intent",
                    "text": "ship it",
                }],
                "turns": [{
                    "turn_id": "u-1",
                    "role": "user",
                    "content": "hello",
                }],
                "thread_id": "tA",
                "turn_policy": "archive",
            })
            assert report["facts_added"] == 1, report
            assert report["essence_ops_applied"] == 1, report
            assert report["turns_added"] == 1, report
            out = db.essence(thread="tA", budget=2048)
            assert "ship it" in out, f"essence not rendered:\n{out}"
        finally:
            db.close()
    print("ok  commit_deltas end-to-end (12.7c)")


def test_commit_deltas_validation_is_atomic():
    """Phase 12.7c: a dim-mismatched fact fails the whole batch; no write."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "atomic.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        try:
            before = len(db)
            try:
                db.commit_deltas({
                    "facts": [
                        {
                            "content": "ok",
                            "memory_type": "semantic",
                            "vector": [1.0, 0.0, 0.0, 0.0],
                        },
                        {
                            "content": "wrong-dim",
                            "memory_type": "semantic",
                            "vector": [1.0, 0.0],
                        },
                    ],
                })
            except RuntimeError as e:
                msg = str(e).lower()
                assert "dim" in msg or "vector" in msg, msg
            else:
                raise AssertionError("expected RuntimeError on dim mismatch")
            after = len(db)
            assert before == after, \
                f"commit_deltas must be atomic on validation failure: {before} -> {after}"
        finally:
            db.close()
    print("ok  commit_deltas validation is atomic (12.7c)")



def test_commit_deltas_text_only_facts_use_one_embed_call():
    """12.7d + v0.33.0 (RB-035.3): facts without `vector` are embedded with
    the registered embedder, together with turns, in one call; v9 essence
    rows are stored vectorless and skip embedding."""
    calls = []
    inner = _fake_embedder(4)

    def counting(texts):
        calls.append(len(texts))
        return inner(texts)

    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "embed.mnemo"), "passphrase", dimensions=4)
        try:
            db.insert_default_manifest()
            db.set_embedder(counting, name="fake-4d", dimensions=4, normalize=True)
            calls.clear()
            report = db.commit_deltas({
                "facts": [
                    {"content": "the user prefers tea", "memory_type": "semantic"},
                    {"content": "explicit", "memory_type": "semantic",
                     "vector": [0.0, 1.0, 0.0, 0.0]},
                ],
                "essence_ops": [{"kind": "add", "thread": "t", "section": "intent",
                                 "text": "ship 12.7d"}],
                "turns": [{"turn_id": "u1", "role": "user", "content": "hello"}],
                "thread_id": "t",
            })
            assert report["facts_added"] == 2, report
            assert report["essence_ops_applied"] == 1, report
            assert report["turns_added"] == 1, report
            assert calls == [2], (
                f"expected one embed call of 2 texts (1 fact + 1 turn; v9 essence is vectorless), got {calls}"
            )
            hits = db.recall_text("the user prefers tea", top_k=1)
            assert hits and hits[0]["content"] == "the user prefers tea", hits
        finally:
            db.close()
    print("ok  commit_deltas embeds text-only facts in one call (12.7d)")


def test_thread_export_is_ingest_shape_and_round_trips():
    """12.7d: thread_export returns {turn_id, role, content, timestamp}
    dicts in order; re-ingesting them skips every turn."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "export.mnemo"), "passphrase", dimensions=4)
        try:
            db.insert_default_manifest()
            db.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4, normalize=True)
            long_text = "x" * 10_000  # chunked at 8 KB
            db.ingest_thread("t", [
                {"turn_id": "b", "role": "user", "content": "first", "timestamp": 1700000000},
                {"turn_id": "a", "role": "assistant", "content": long_text},
            ])
            exported = db.thread_export("t")
            assert [t["turn_id"] for t in exported] == ["b", "a"], exported
            assert exported[0] == {"turn_id": "b", "role": "user", "content": "first",
                                   "timestamp": 1700000000}, exported[0]
            assert exported[1]["content"] == long_text
            assert "vector" not in exported[1] and "metadata" not in exported[1]
            again = db.ingest_thread("t", exported)
            assert again["added_records"] == 0, again
            assert again["skipped_existing_turns"] == 2, again
        finally:
            db.close()
    print("ok  thread_export ingest shape + no-op round trip (12.7d)")


def test_about_essence():
    """12.7d: about_essence() renders the project essence, or None."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "about.mnemo"), "passphrase", dimensions=4)
        try:
            db.insert_default_manifest()
            assert db.about_essence() is None
            db.essence_add("conventions", "repeat relay prompts verbatim", project=True)
            render = db.about_essence()
            assert render and "repeat relay prompts verbatim" in render, render
        finally:
            db.close()
    print("ok  about_essence (12.7d)")


def test_recent():
    """12.2: recent(n) lists the newest live facts, superseded and essence
    items left out, and isn't counted as an access."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "recent.mnemo"), "passphrase", dimensions=4)
        try:
            db.insert_default_manifest()
            db.remember("first", "semantic", [1.0, 0.0, 0.0, 0.0])
            db.remember("second", "semantic", [0.0, 1.0, 0.0, 0.0])
            db.essence_add("conventions", "not a memory here", project=True)
            got = [m["content"] for m in db.recent(10)]
            assert set(got) == {"first", "second"}, got
            assert len(db.recent(1)) == 1
            assert all(m["access_count"] == 0 for m in db.recent())
        finally:
            db.close()
    print("ok  recent (12.2)")


def test_identical_keyed_rewrite_is_unchanged():
    """v0.16: re-writing a key with the same value and a real-valued vector
    is a no-op on a v9 file (it was compared before the fp16 rounding, so
    each such write added a version)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "same.mnemo")
        v = [0.1, 0.2, 0.3, 0.7]
        db = mnemo.open(path, "passphrase", dimensions=4)
        try:
            r1 = db.remember("the value", "semantic", v, key="fact.same")
            r2 = db.remember("the value", "semantic", v, key="fact.same")
            assert r1["outcome"] == "added", r1
            assert r2 == {"id": r1["id"], "outcome": "unchanged"}, r2
        finally:
            db.close()
        db = mnemo.open(path, "passphrase")
        try:
            r3 = db.remember("the value", "semantic", v, key="fact.same")
            assert r3["outcome"] == "unchanged", r3
            assert len(db.history("fact.same")) == 1
        finally:
            db.close()
    print("ok  identical keyed re-write is unchanged (v0.16)")


def test_visibility_freshness_and_counts():
    """v0.17 (13a step 7): private records only when asked, stale(), and
    kind_counts()."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "v.mnemo"), "passphrase", dimensions=4)
        try:
            v = [1.0, 0.0, 0.0, 0.0]
            db.remember("shown", "semantic", v)
            db.remember("hidden", "semantic", v, visibility="private")
            db.remember("to review", "semantic", [0.0, 1.0, 0.0, 0.0], review_by=1600000000)
            got = [h["content"] for h in db.recall(v, top_k=5)]
            assert "hidden" not in got and "shown" in got, got
            got = [h["content"] for h in db.recall(v, top_k=5, visibility=["all"])]
            assert "hidden" in got, got
            st = db.stale()
            assert [x["text"] for x in st] == ["to review"] and st[0]["what"] == "fact", st
            c = db.kind_counts()
            assert c == {"facts": 3, "turns": 0, "essence": 0, "coordination": 0, "tombstones": 0}, c
            # v0.21.0: a delete leaves a tombstone, counted on its own.
            db.delete(db.remember("gone", "semantic", [0.0, 0.0, 1.0, 0.0]))
            c = db.kind_counts()
            assert c["facts"] == 3 and c["tombstones"] == 1, c
            assert db.about(visibility=["all"]) == db.about()
            try:
                db.recall(v, visibility=["secret"])
                raise AssertionError("a bad level was accepted")
            except mnemo.InvalidArgumentError:
                pass
        finally:
            db.close()


def test_tasks():
    """v0.17 (13a step 4): task_add, task_next, task_update, tasks,
    task_get, with after, pre_approved and a lost owner."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "t.mnemo"), "passphrase", dimensions=4)
        try:
            db.set_author("planner-a")
            a = db.task_add("Step 1", role="worker")
            assert a == {"slug": "step-1", "status": "queued", "outcome": "added"}, a
            assert db.task_add("Step 1", role="worker")["outcome"] == "unchanged"
            db.task_add("Step 2", "messages", role="worker", after=["step-1"], slug="step-2")
            db.set_author("worker-a")
            t = db.task_next("worker")
            assert t["task"]["slug"] == "step-1" and t["task"]["owner"] == "worker-a", t
            assert db.task_next("worker") is None
            n = db.task_update("step-1", None, "going", token=t["token"])
            assert n["token"] == t["token"] and n["retaken"] is False and n["expires_at"], n
            assert db.task_update("step-1", "ready", token=t["token"])["task"]["status"] == "ready"
            db.set_author("worker-b")
            try:
                db.task_update("step-1", None, "a note")
                raise AssertionError("a stranger's note on a ready task was accepted")
            except mnemo.InvalidArgumentError:
                pass
            db.set_author("planner-a")
            assert db.task_update("step-1", "done", "merged")["task"]["status"] == "done"
            db.set_author("worker-b")
            assert db.task_next("worker")["task"]["slug"] == "step-2"
            db.set_author("worker-a")
            assert db.task_update("step-2", "blocked") == {"outcome": "lost", "reason": "taken_back"}
            g = db.task_get("step-1")
            assert [h["to"] for h in g["history"]] == ["active", "active", "ready", "done"], g
            assert [x["slug"] for x in db.tasks(status="done")] == ["step-1"]
            assert db.task_get("nope") is None
            # v0.18.1: refs.
            db.task_add("Fix it", slug="fix-it", refs=["RB-014.1", "src/a.rs:1"])
            assert db.task_get("fix-it")["refs"] == ["RB-014.1", "src/a.rs:1"]
            assert db.task_get("step-1")["refs"] == []
        finally:
            db.close()


def test_findings():
    """v0.18.0 (13a step 8b): finding_add, finding_triage, finding_verify,
    findings and finding_get, with a refused transition."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "f.mnemo"), "passphrase", dimensions=4)
        try:
            db.set_author("reviewer-b")
            f = db.finding_add("RB-014.1", "CORRECTNESS", "HIGH", "The race", "Why.", refs=["a.rs:1"])
            assert (f["id"], f["batch"], f["status"], f["author"], f["refs"]) == (
                "RB-014.1", "RB-014", "open", "reviewer-b", ["a.rs:1"]), f
            try:
                db.finding_add("RB-014.1", "PERF", "LOW", "again")
                raise AssertionError("a taken id was accepted")
            except mnemo.InvalidArgumentError:
                pass
            db.finding_add("RB-014.2", "PERF", "LOW", "Slower")
            db.set_author("planner-a")
            t = db.finding_triage("RB-014.1", "accepted", "Fix in v0.18.0")
            assert (t["status"], t["triage"], t["triaged_by"]) == ("accepted", "Fix in v0.18.0", "planner-a"), t
            db.set_author("reviewer-b")
            v = db.finding_verify("RB-014.1", "abc1234")
            assert (v["status"], v["verified_ref"]) == ("verified", "abc1234"), v
            try:
                db.finding_verify("RB-014.2", "abc")
                raise AssertionError("open -> verified was accepted")
            except mnemo.InvalidArgumentError:
                pass
            assert [x["id"] for x in db.findings()] == ["RB-014.1", "RB-014.2"]
            assert [x["id"] for x in db.findings(status="open")] == ["RB-014.2"]
            g = db.finding_get("RB-014.1")
            assert [h["to"] for h in g["history"]] == ["accepted", "verified"], g
            assert db.finding_get("RB-1.1") is None
            # RB-014: the record id; a SECURITY finding is verified only
            # against a release tag.
            assert len(g["record_id"]) == 26, g
            db.finding_add("RB-014.3", "SECURITY", "MEDIUM", "Held")
            db.set_author("planner-a")
            db.finding_triage("RB-014.3", "accepted", "Fix it")
            db.set_author("reviewer-b")
            try:
                db.finding_verify("RB-014.3", "abc1234")
                raise AssertionError("a SECURITY finding was verified against a commit")
            except mnemo.InvalidArgumentError:
                pass
            assert db.finding_verify("RB-014.3", "v0.18.0")["status"] == "verified"
        finally:
            db.close()


def test_claims_and_presence():
    """v0.17 (13a step 3): claim, renew, release, check_claim, claims,
    touch_presence and who."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "c.mnemo"), "passphrase", dimensions=4)
        try:
            try:
                db.claim("t")
                raise AssertionError("a claim without an agent was accepted")
            except mnemo.InvalidArgumentError:
                pass
            db.set_author("worker-a")
            c = db.claim("PLAN.md tail", ttl=600)
            assert c["status"] == "claimed" and len(c["token"]) == 32, c
            tok = c["token"]
            db.set_author("worker-b")
            h = db.claim("PLAN.md tail")
            assert h["status"] == "held_by" and h["agent"] == "worker-a", h
            assert db.check_claim("PLAN.md tail", "nope") == {"status": "lost"}
            assert db.check_claim("PLAN.md tail", tok)["status"] == "held"
            assert db.renew("PLAN.md tail", tok, 120)["status"] == "held"
            assert [x["holder"] for x in db.claims()] == ["worker-a"]
            assert db.touch_presence("worker", "python") is True
            assert db.touch_presence("worker", "python") is False
            w = db.who()
            assert w[0]["agent"] == "worker-b" and w[0]["alive"] is None and w[0]["tool"] == "python", w
            assert db.release("PLAN.md tail", tok) == {"status": "released"}
            assert db.release("PLAN.md tail", tok) == {"status": "lost"}
            assert db.claims() == []
        finally:
            db.close()


def test_messages_post_inbox_ack():
    """v0.17 (13a step 2): post, inbox (by id, role, all; never one's own),
    mark_seen, ack, the hop count, and prune_messages."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "m.mnemo"), "passphrase", dimensions=4)
        try:
            db.set_author("planner-a")
            a = db.post("worker-a", "step 2", "messages", refs=["PR 106"])
            assert a["from"] == "planner-a" and a["hops"] == 0 and a["status"] == "unread"
            b = db.post("role:worker", "for any worker")
            db.post("all", "worker-a's own", sender="worker-a")
            got = [m["id"] for m in db.inbox("worker-a", "worker")]
            assert got == [a["id"], b["id"]], got
            assert db.mark_seen([a["id"]]) == 1
            r = db.post("planner-a", "re: step 2", conversation=a["conversation"], sender="worker-a")
            assert r["hops"] == 1
            assert db.ack(a["id"], "on it", by="worker-a") == "acked"
            assert db.ack(a["id"]) == "unchanged"
            assert [m["id"] for m in db.inbox("worker-a", "worker")] == [b["id"]]
            acked = [m for m in db.inbox("worker-a", unread_only=False) if m["id"] == a["id"]][0]
            assert acked["status"] == "acked" and acked["delivery"] == "done" and acked["acked_at"]
            assert db.prune_messages() == 0
            try:
                db.post("worker a", "bad")
                raise AssertionError("an invalid address was accepted")
            except mnemo.InvalidArgumentError:
                pass
        finally:
            db.close()


def test_author_default_agent_and_freshness():
    """v0.17 (13a step 1): set_author stamps _mnemo.author on new records;
    the manifest's default agent; visibility, review_by and as_of."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "a.mnemo"), "passphrase", dimensions=4)
        try:
            db.insert_default_manifest()
            assert db.default_agent() is None
            assert db.set_default_agent("cursor-agent") == "updated"
            assert db.set_default_agent("cursor-agent") == "unchanged"
            assert db.default_agent() == "cursor-agent"
            db.set_author("worker-a")
            r = db.remember("a fact", "semantic", [1.0, 0.0, 0.0, 0.0],
                            visibility="private", review_by=1900000000, as_of=1700000000)
            m = db.get(r["id"] if isinstance(r, dict) else r)
            meta = m["metadata"]
            assert meta["_mnemo.author"] == "worker-a", meta
            assert meta["_mnemo.visibility"] == "private"
            assert meta["_mnemo.review_by"] == 1900000000
            assert meta["_mnemo.as_of"] == 1700000000
            mid = r["id"] if isinstance(r, dict) else r
            assert db.update(mid, visibility="public")["outcome"] == "updated"
            assert db.get(mid)["metadata"]["_mnemo.visibility"] == "public"
            for bad in [dict(visibility="secret"), dict(review_by=-1)]:
                try:
                    db.remember("x", "semantic", [1.0, 0.0, 0.0, 0.0], **bad)
                    raise AssertionError(f"{bad} should be refused")
                except ValueError:
                    pass
            try:
                db.set_author("not valid!")
                raise AssertionError("a bad author should be refused")
            except ValueError:
                pass
            assert db.set_default_agent(None) == "updated"
            assert db.default_agent() is None
        finally:
            db.close()
    print("ok  author, default agent and freshness (v0.17)")


def test_open_with_key():
    """PERF-1 step 7: raw-key databases."""
    key = mnemo.generate_key()
    assert isinstance(key, bytes) and len(key) == 32
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "keyed.mnemo")
        db = mnemo.open_with_key(path, key, dimensions=4)
        db.remember("held by a keychain", "semantic", [1.0, 0.0, 0.0, 0.0])
        db.close()
        db = mnemo.open_with_key(path, key, read_only=True)
        assert len(db) == 1
        db.close()
        # RB-037.1: header-only read-only key_opens works without locks or sidecars.
        assert mnemo.key_opens(path, key) is True
        assert mnemo.key_opens(path, mnemo.generate_key()) is False
        assert not os.path.exists(path + ".mnemo-shared")
        try:
            mnemo.key_opens(path, b"short")
        except ValueError:
            pass
        else:
            raise AssertionError("key_opens with non-32-byte key must raise ValueError")
        try:
            mnemo.open_with_key(path, mnemo.generate_key())
        except RuntimeError:
            pass
        else:
            raise AssertionError("a wrong key must not open the file")
        try:
            mnemo.open_with_key(path, b"short")
        except ValueError:
            pass
        else:
            raise AssertionError("a key that isn't 32 bytes is a ValueError")
        key2 = mnemo.generate_key()
        db = mnemo.open_with_key(path, key)
        db.rekey_with_key(key2)
        db.close()
        db = mnemo.open_with_key(path, key2)
        assert len(db) == 1
        db.close()
    print("ok  open_with_key / generate_key / rekey_with_key (PERF-1 step 7)")


def test_keyword_and_hybrid_recall_on_v9():
    """FMT-9d: `keywords` on a v9 file (the default format from v0.11)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        assert db.stats()["format_version"] == 9, "new files are v9"
        db.remember("shipped BP.1 with the new parser", "semantic",
                    [1.0, 0.0, 0.0, 0.0])
        db.remember("BP review, item 1", "semantic", [0.0, 1.0, 0.0, 0.0])
        db.remember("the user likes tea", "semantic", [0.0, 0.0, 1.0, 0.0])
        db.flush()
        # Keyword-only: no vector, no embedder.
        hits = db.recall([], keywords="BP.1", top_k=3)
        assert hits[0]["content"].startswith("shipped BP.1"), hits
        assert all("tea" not in h["content"] for h in hits)
        # Hybrid: the keyword match lifts a weaker vector match.
        hits = db.recall([0.0, 0.0, 1.0, 0.2], keywords="BP.1",
                         keyword_weight=2.0, top_k=1)
        assert hits[0]["content"].startswith("shipped BP.1"), hits
        db.close()
    print("ok  keyword and hybrid recall (v9)")


def test_turn_compression_knob_on_v9():
    """FMT-9e: set_turn_compress_after on a v9 file; turns round-trip
    whether they're stored plain or compressed."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        db.set_embedder(_fake_embedder(4), name="fake-4d", dimensions=4, normalize=True)
        text = "the agent decided to flush after tests pass " * 60
        db.ingest_thread("recent", [{"turn_id": "r", "role": "user", "content": text}])
        db.set_turn_compress_after(0)
        db.ingest_thread("now", [{"turn_id": "n", "role": "user", "content": text}])
        db.flush()
        db.close()
        db = mnemo.open(path, "passphrase", dimensions=4)
        assert db.thread_export("recent")[0]["content"] == text
        assert db.thread_export("now")[0]["content"] == text
        db.close()
    print("ok  turn compression knob (v9)")


def test_recall_text_keywords_and_vector_cache_budget():
    """v0.11: `recall_text(keywords=)` (hybrid recall from text) and
    `set_vector_cache_budget` (a budget below the column pages it)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "passphrase", dimensions=4)
        # Every text embeds to the same vector, so only the keywords can
        # separate the candidates.
        db.set_embedder(lambda texts: [[1.0, 0.5, 0.25, 0.125] for _ in texts],
                        name="flat-4d", dimensions=4, normalize=False)
        db.remember_text("shipped BP.1 with the new parser", "semantic")
        db.remember_text("BP review, item 1", "semantic")
        db.remember_text("the user likes tea", "semantic")
        db.flush()
        hits = db.recall_text("which release had the parser?", top_k=3,
                              keywords="BP.1", keyword_weight=2.0)
        assert hits[0]["content"].startswith("shipped BP.1"), hits
        plain = db.recall_text("which release had the parser?", top_k=3)
        assert len(plain) == 3

        want = [h["id"] for h in db.recall([1.0, 0.0, 0.0, 0.0], top_k=3,
                                           track_access=False)]
        db.set_vector_cache_budget(0)  # paged: same results, less memory
        got = [h["id"] for h in db.recall([1.0, 0.0, 0.0, 0.0], top_k=3,
                                          track_access=False)]
        assert got == want, (got, want)
        db.set_vector_cache_budget(96 * 1024 * 1024)
        db.close()
    print("ok  recall_text keywords + set_vector_cache_budget (v0.11)")


def test_query_fn_and_hybrid_recall_text():
    """v0.15 (12.3 step 4): `set_embedder(query_fn=, query_convention=)`
    embeds `recall_text`'s query with the query side, the convention is part
    of the identity, and `recall_text` is hybrid by default (`keywords=""`
    opts out)."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "t.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.remember("doc-side", "semantic", [1.0, 0.0, 0.0, 0.0])
        db.remember("query-side", "semantic", [0.0, 1.0, 0.0, 0.0])
        doc = lambda texts: [[1.0, 0.0, 0.0, 0.0] for _ in texts]
        query = lambda texts: [[0.0, 1.0, 0.0, 0.0] for _ in texts]
        for bad in ({"query_fn": query}, {"query_convention": "q1"}):
            try:
                db.set_embedder(doc, name="m", dimensions=4, **bad)
            except ValueError:
                pass
            else:
                raise AssertionError(f"{bad} should raise ValueError")
        db.set_embedder(doc, name="m", dimensions=4, query_fn=query,
                        query_convention="q1")
        hits = db.recall_text("anything", top_k=1, keywords="")
        assert hits[0]["content"] == "query-side", hits
        db.close()
        # The convention is recorded: the same model without it is refused.
        db = mnemo.open(path, "pw")
        try:
            db.set_embedder(doc, name="m", dimensions=4)
        except RuntimeError as e:
            assert "query_convention" in str(e), e
        else:
            raise AssertionError("a different query convention should be refused")
        db.close()

        path = os.path.join(d, "h.mnemo")
        db = mnemo.open(path, "pw", dimensions=4)
        db.set_embedder(lambda texts: [[1.0, 0.5, 0.25, 0.125] for _ in texts],
                        name="flat-4d", dimensions=4, normalize=False)
        db.remember_text("the deploy key is in mnemo.nosync", "semantic")
        db.remember_text("the user likes tea", "semantic")
        assert db.stats()["keyword_tokenizer"] == "2"
        hybrid = db.recall_text("where is nosync", top_k=2)
        plain = db.recall_text("where is nosync", top_k=2, keywords="")
        assert hybrid[0]["content"].endswith("mnemo.nosync"), hybrid
        assert hybrid[0]["score"] > plain[0]["score"], (hybrid, plain)
        db.close()
    print("ok  query_fn + query_convention + hybrid recall_text (v0.15)")


def test_remember_supersedes_a_named_memory():
    """v0.15 (12.3 step 5b): `remember(..., key=, supersedes=)` puts an
    unkeyed memory under the key as its first version and supersedes it."""
    with tempfile.TemporaryDirectory() as d:
        db = mnemo.open(os.path.join(d, "t.mnemo"), "pw", dimensions=4)
        old = db.remember("Rust MSRV is 1.75", "semantic", [1.0, 0.5, 0.0, 0.0])
        try:
            db.remember("x", "semantic", [1.0, 0.0, 0.0, 0.0], supersedes=old)
        except ValueError:
            pass
        else:
            raise AssertionError("supersedes= without key= should raise ValueError")
        r = db.remember("The MSRV is 1.92", "semantic", [0.5, 1.0, 0.0, 0.0],
                        key="fact.msrv", supersedes=old)
        assert r["outcome"] == "superseded", r
        hist = [m["content"] for m in db.history("fact.msrv")]
        assert hist == ["The MSRV is 1.92", "Rust MSRV is 1.75"], hist
        hits = db.recall([], keywords="MSRV", track_access=False)
        assert [h["content"] for h in hits] == ["The MSRV is 1.92"], hits
        # The text path, and matching content adopts the old record as is.
        db.set_embedder(lambda texts: [[1.0, 0.25, 0.0, 0.0] for _ in texts],
                        name="flat", dimensions=4)
        old2 = db.remember_text("format v9", "semantic")
        r = db.remember_text("format v9", "semantic", key="fact.format", supersedes=old2)
        assert r == {"id": old2, "outcome": "updated"}, r
        try:
            db.remember_text("again", "semantic", key="fact.other", supersedes=old)
        except RuntimeError as e:
            assert "already superseded" in str(e), e
        else:
            raise AssertionError("an already superseded memory should be refused")
        db.close()
    print("ok  remember(key=, supersedes=) adopts a named memory (v0.15)")


def test_builtin_embedder_offline():
    """v0.15 (12.3 step 5): the built-in embedder in a wheel with it, with a
    cache of its own and a download base nothing listens on, so nothing
    reaches the network or the real cache. `MNEMO_TEST_MODEL_DIR` (a
    directory with the model's files) adds a run with the model."""
    import socket

    info = mnemo.builtin_embedder_info()
    if not info["available"]:
        print("ok  builtin_embedder_info: this wheel has no built-in embedder")
        return
    assert info["model"] == "Snowflake/snowflake-arctic-embed-xs", info
    assert info["identity"].startswith(info["model"] + "@"), info
    assert info["dimensions"] == 384 and info["download_bytes"] == 90_985_042, info
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    saved = {k: os.environ.get(k) for k in ("MNEMO_CACHE_DIR", "MNEMO_MODEL_URL")}
    with tempfile.TemporaryDirectory() as d:
        os.environ["MNEMO_CACHE_DIR"] = os.path.join(d, "cache")
        os.environ["MNEMO_MODEL_URL"] = f"http://127.0.0.1:{port}"
        try:
            info = mnemo.builtin_embedder_info()
            assert info["installed"] is False, info
            assert info["cache_dir"].startswith(os.path.join(d, "cache")), info
            for call in (mnemo.install_builtin_embedder,
                         lambda: mnemo.open(os.path.join(d, "t.mnemo"), "pw",
                                            dimensions=384).use_builtin_embedder()):
                try:
                    call()
                except RuntimeError as e:
                    assert "download of config.json failed" in str(e), e
                else:
                    raise AssertionError("an offline download should raise")
            model = os.environ.get("MNEMO_TEST_MODEL_DIR")
            if model:
                db = mnemo.open(os.path.join(d, "m.mnemo"), "pw", dimensions=384)
                db.use_builtin_embedder(model_dir=model)
                db.remember_text("snapshot_list returns every snapshot", "semantic")
                db.remember_text("The release needs one approval click", "semantic")
                hits = db.recall_text("what does `snapshot_list` return", top_k=1,
                                      track_access=False)
                assert hits[0]["content"].startswith("snapshot_list"), hits
                db.close()
        finally:
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
    print("ok  the built-in embedder: info, and offline errors (v0.15)")


# --- 12.4 shared mode (v0.14.0 step 4a) --------------------------------------

def _shared_file(d, n=0):
    """A closed brain with `n` memories, for `shared=True` (which never
    creates a file)."""
    path = os.path.join(d, "s.mnemo")
    db = mnemo.open(path, "pw", dimensions=2)
    for i in range(n):
        db.remember(f"seed {i}", "semantic", [1.0, float(i)])
    db.close()
    return path


def test_shared_handles_see_each_others_writes():
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 1)
        a = mnemo.open(path, "pw", shared=True)
        b = mnemo.open(path, "pw", shared=True, wait=2.0)
        assert a.shared and b.shared
        assert repr(a).endswith("shared>"), repr(a)
        a.remember("from a", "semantic", [1.0, 0.0])
        # No flush: each write commits before it returns.
        assert len(b) == 2
        assert {m["content"] for m in b.memories()} == {"seed 0", "from a"}
        hits = b.recall([1.0, 0.0], top_k=1)
        assert hits and hits[0]["content"] in {"seed 0", "from a"}
        b.cache_put("ns", "k", b"value")
        assert a.cache_get("ns", "k")["value"] == b"value"
        a.flush()  # nothing to do
        assert a.notices() == [] and b.notices() == []
        # A plain handle holds the lock for its life; shared ones hold
        # nothing between calls, so a plain open gets in now.
        a.close()
        b.close()
        plain = mnemo.open(path, "pw")
        assert len(plain) == 2
        assert plain.notices() == [] and not plain.shared
        plain.close()
    print("ok  shared: two handles see each other's writes (12.4)")


def test_shared_handle_waits_for_a_plain_one_then_raises_locked():
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 1)
        s = mnemo.open(path, "pw", shared=True, wait=0.3)
        plain = mnemo.open(path, "pw")
        t = time.time()
        try:
            len(s)
            raise AssertionError("expected LockedError")
        except mnemo.LockedError:
            pass
        assert time.time() - t >= 0.25, "it waited its deadline"
        plain.close()
        assert len(s) == 1
        s.close()
    print("ok  shared: waits its deadline for a plain handle, then LockedError")


def test_shared_mode_exception_types():
    def raises(kind, fn):
        try:
            fn()
        except kind as e:
            assert isinstance(e, mnemo.MnemoError), type(e)
            return e
        raise AssertionError(f"expected {kind.__name__}")

    for name in ("CancelledError", "UnsupportedError", "MaybeStoredError",
                 "ReplacedDuringWriteError", "ReplacedError"):
        assert issubclass(getattr(mnemo, name), mnemo.MnemoError), name
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 1)
        s = mnemo.open(path, "pw", shared=True)
        # A file-wide setting: refused, and nothing changed.
        raises(mnemo.UnsupportedError, lambda: s.set_max_snapshots(3))
        raises(mnemo.UnsupportedError, lambda: s.set_cache_budget("ns", 1, 1))
        s.set_cache_capacity(64)  # per handle: fine
        assert len(s) == 1

        # Cancelled: a call waiting for a plain handle's lock, cancelled
        # from another thread; a new token lets the handle carry on.
        import threading
        token = mnemo.CancelToken()
        w = mnemo.open(path, "pw", shared=True, wait=30.0, cancel=token)
        plain = mnemo.open(path, "pw")
        threading.Timer(0.2, token.cancel).start()
        t = time.time()
        raises(mnemo.CancelledError, lambda: w.remember("x", "semantic", [1.0, 0.0]))
        assert time.time() - t < 10
        assert token.cancelled
        plain.close()
        raises(mnemo.CancelledError, lambda: len(w))
        w.set_cancel(mnemo.CancelToken())
        assert len(w) == 1
        w.set_cancel(None)
        w.close()

        # MaybeStored: commit_deltas commits inside its window; a write
        # failed after that commit's point is reported as maybe stored.
        maybe = 0
        for n in range(60):
            mnemo._dev_set_writes_until_fail(n)
            try:
                s.commit_deltas({"thread_id": "t", "facts": [
                    {"content": f"fact {n}", "memory_type": "semantic", "vector": [1.0, 0.0]}]})
                mnemo._dev_set_writes_until_fail(-1)
                break
            except mnemo.MaybeStoredError:
                maybe += 1
            except mnemo.MnemoError:
                pass
            finally:
                mnemo._dev_set_writes_until_fail(-1)
        assert maybe > 0, "no failure came back as MaybeStoredError"

        # ReplacedDuringWrite: another file renamed over the path during
        # the commit (as an older compactor would).
        other = os.path.join(d, "other.mnemo")
        import shutil
        shutil.copy(path, other)
        mnemo._dev_rename_after_next_shared_commit(other, path)
        e = raises(mnemo.ReplacedDuringWriteError,
                   lambda: s.remember("lost", "semantic", [1.0, 0.0]))
        assert "replaced" in str(e)

        # Replaced, shared (RB-008.3): a file renamed over the path just
        # before the commit. Nothing was written; calling again is safe.
        shutil.copy(path, other)
        mnemo._dev_rename_before_next_shared_commit(other, path)
        e = raises(mnemo.ReplacedError,
                   lambda: s.remember("refused", "semantic", [1.0, 0.0]))
        assert e.shared is True, e.shared
        assert "next call follows the new file" in str(e), str(e)
        s.remember("called again", "semantic", [1.0, 0.0])
        s.close()

        # Replaced, plain: a copy renamed over the path under a live handle.
        plain = mnemo.open(path, "pw")
        plain.remember("pending", "semantic", [1.0, 0.0])
        shutil.copy(path, other)
        os.replace(other, path)
        e = raises(mnemo.ReplacedError, plain.flush)
        assert e.shared is False, e.shared
        assert "Reopen" in str(e), str(e)
        # close flushes, refuses the same way, and still releases the file.
        raises(mnemo.ReplacedError, plain.close)

        # Arguments.
        for bad in (dict(read_only=True), dict(wait=-1.0), dict(wait=float("nan"))):
            try:
                mnemo.open(path, "pw", shared=True, **bad)
                raise AssertionError(f"expected ValueError for {bad}")
            except ValueError:
                pass
        raises(mnemo.MnemoError,
               lambda: mnemo.open(os.path.join(d, "missing.mnemo"), "pw", shared=True))
        plain = mnemo.open(path, "pw")
        try:
            plain.set_cancel(None)
            raise AssertionError("expected ValueError")
        except ValueError:
            pass
        plain.close()
    print("ok  shared: CancelledError, UnsupportedError, MaybeStoredError, "
          "ReplacedDuringWriteError, ReplacedError (12.4)")


def test_shared_notices_are_warned_once():
    import warnings
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 1)
        # Something that isn't a directory at the sidecar's name.
        with open(path + ".mnemo-shared", "w") as f:
            f.write("in the way")
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            s = mnemo.open(path, "pw", shared=True)
        msgs = [str(w.message) for w in caught if issubclass(w.category, UserWarning)]
        assert len(msgs) == 1 and "sidecar" in msgs[0], msgs
        assert len(s.notices()) == 1 and "sidecar" in s.notices()[0]
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            s.remember("still works", "semantic", [1.0, 0.0])
            assert len(s) == 2
        assert not caught, "the notice is warned once, at open"
        s.close()
    print("ok  shared: notices() and one UserWarning each")


def test_shared_rekey_session_and_embedder():
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 1)
        s = mnemo.open(path, "pw", shared=True)
        s.set_embedder(_fake_embedder(2), name="model-a", dimensions=2, normalize=True)
        s.remember_text("by text", "semantic")
        other = mnemo.open(path, "pw", shared=True)
        # Recorded already: attached without a write.
        other.set_embedder(_fake_embedder(2), name="model-a", dimensions=2, normalize=True)
        # The fake embedder can put "by text" on the seed's axis: a tie.
        hits = other.recall_text("by text", top_k=2)
        assert "by text" in {h["content"] for h in hits}, hits

        # A rekey through the shared handle updates the passphrase it keeps,
        # so it follows a compaction under the new one.
        s.rekey("pw2", fast=True)
        mnemo.compact_file(path, "pw2")
        assert len(s) == 2

        sess = s.session("agent-1")
        sess.add_turn(mnemo.Turn.user("hello", [1.0, 0.0]))
        assert sess.recall([1.0, 0.0], top_k=5)
        assert sess.close() == 1
        assert len(s) == 3
        s.close()
        other.close()
    print("ok  shared: rekey keeps the secret current; sessions; set_embedder")


_SHARED_CHILD = r"""
import sys, mnemo_engine as mnemo
path, tag, n = sys.argv[1], sys.argv[2], int(sys.argv[3])
db = mnemo.open(path, "pw", shared=True, wait=30.0)
for i in range(n):
    db.remember(f"{tag}-{i}", "semantic", [1.0, float(i)])
    if i % 5 == 0:
        assert len(db) >= i + 1
db.close()
"""


def test_two_python_processes_share_a_file():
    import subprocess
    import sys
    with tempfile.TemporaryDirectory() as d:
        path = _shared_file(d, 0)
        n = 25
        procs = [subprocess.Popen([sys.executable, "-c", _SHARED_CHILD, path, tag, str(n)])
                 for tag in ("p1", "p2")]
        mine = mnemo.open(path, "pw", shared=True, wait=30.0)
        for i in range(n):
            mine.remember(f"parent-{i}", "semantic", [0.5, float(i)])
        for p in procs:
            assert p.wait(timeout=120) == 0, "a child process failed"
        got = {m["content"] for m in mine.memories()}
        want = {f"{t}-{i}" for t in ("p1", "p2", "parent") for i in range(n)}
        assert got == want, sorted(want - got)
        assert mine.verify() == 3 * n
        mine.close()
    print("ok  shared: two Python processes and this one write one file")

def _assert_no_group_key(obj, ctx=""):
    import json
    blob = json.dumps(obj)
    assert "group_key" not in blob, f"group_key leaked in {ctx}: {blob}"


def test_sync_folder_round_trip_and_zero_group_key_leak():
    with tempfile.TemporaryDirectory() as d:
        a_path = os.path.join(d, "a.mnemo")
        b_path = os.path.join(d, "b.mnemo")
        sync_dir = os.path.join(d, "sync")

        with mnemo.open(a_path, "sync-pw", dimensions=4) as a:
            assert a.sync_status() is None
            base_id = a.remember("base fact", "semantic", [1.0, 0.2, 0.3, 0.4])
            a.flush()
            init_rep = a.sync_init(label="py-a", dir=sync_dir)
            _assert_no_group_key(init_rep, "sync_init")
            assert init_rep["state"]["device_label"] == "py-a"

            clone_rep = a.sync_clone(b_path, label="py-b")
            _assert_no_group_key(clone_rep, "sync_clone")
            assert clone_rep["state"]["device_label"] == "py-b"
            assert clone_rep["state"]["replica_id"] != init_rep["state"]["replica_id"]

            a.remember("from py-a", "semantic", [0.4, 1.0, 0.2, 0.1])
            a.update(base_id, content="base edited on A", vector=[0.9, 0.2, 0.3, 0.4])
            a.flush()

            exp_rep = a.sync_export()
            _assert_no_group_key(exp_rep, "sync_export")
            assert len(exp_rep["envelopes"]) == 1

        with mnemo.open(b_path, "sync-pw", shared=True) as b:
            saved_dir = b.sync_set_dir(sync_dir)
            assert saved_dir is not None
            b.remember("from py-b", "semantic", [0.1, 0.3, 1.0, 0.5])
            b.update(base_id, content="base edited on B", vector=[0.8, 0.2, 0.3, 0.4])
            b.flush()

            dry = b.sync_import_dry_run()
            _assert_no_group_key(dry, "sync_import_dry_run")
            assert dry["dry_run"] is True
            assert dry["envelopes_applied"] == 1
            assert dry["conflicts_detected"] == 1

            imp = b.sync_import()
            _assert_no_group_key(imp, "sync_import")
            assert imp["dry_run"] is False
            assert imp["envelopes_applied"] == 1
            assert imp["conflicts_detected"] == 1

            b_folder = b.sync_folder()
            _assert_no_group_key(b_folder, "sync_folder (B)")
            assert len(b_folder["export"]["envelopes"]) == 1
            assert b_folder["import"]["envelopes_applied"] == 0

            b_status = b.sync_status()
            _assert_no_group_key(b_status, "sync_status (B)")
            assert b_status["conflict_count"] == 1
            assert b_status["pending_changes"] == 0
            assert len(b_status["version_vector"]) == 1

        with mnemo.open(a_path, "sync-pw", shared=True) as a:
            a_folder = a.sync_folder()
            _assert_no_group_key(a_folder, "sync_folder (A)")
            assert a_folder["import"]["envelopes_applied"] == 1
            assert len(a_folder["export"]["envelopes"]) == 0

            # Idempotent follow-up: zero ping-pong!
            again = a.sync_folder()
            assert len(again["export"]["envelopes"]) == 0
            assert again["import"]["envelopes_applied"] == 0

            contents = {m["content"] for m in a.memories()}
            assert "from py-a" in contents
            assert "from py-b" in contents
            a_status = a.sync_status()
            _assert_no_group_key(a_status, "sync_status (A)")
            assert a_status["conflict_count"] == 1
            assert a_status["peer_labels"][clone_rep["state"]["replica_id"]]["label"] == "py-b"

            # Verify --since all and vector dict forms.
            exp_all = a.sync_export(since="all")
            assert len(exp_all["envelopes"]) == 1
            exp_vec = a.sync_export(since={init_rep["state"]["replica_id"]: 0})
            assert len(exp_vec["envelopes"]) == 1
    print("ok  sync: Python round-trip, shared handles, conflicts, and zero group_key leak")


def test_sync_copy_guard_rebind_new_replica_and_dry_run():
    import shutil
    with tempfile.TemporaryDirectory() as d:
        a_path = os.path.join(d, "a.mnemo")
        copy_path = os.path.join(d, "copy.mnemo")
        moved_path = os.path.join(d, "moved.mnemo")
        sync_dir = os.path.join(d, "sync")

        with mnemo.open(a_path, "sync-pw", dimensions=4) as a:
            a.remember("copy test", "semantic", [1.0, 0.0, 0.0, 0.0])
            a.flush()
            a.sync_init(label="orig", dir=sync_dir)

        shutil.copy2(a_path, copy_path)
        with mnemo.open(copy_path, "sync-pw") as c:
            st = c.sync_status()
            _assert_no_group_key(st, "copy sync_status")
            assert st["origin_notice"] is not None
            try:
                c.sync_export(sync_dir)
                assert False, "raw copy export must fail"
            except mnemo.InvalidArgumentError:
                pass
            nr = c.sync_new_replica(label="copied")
            _assert_no_group_key(nr, "sync_new_replica")
            assert nr["previous_replica_id"] != nr["state"]["replica_id"]
            assert c.sync_status()["origin_notice"] is None

        os.rename(a_path, moved_path)
        with mnemo.open(moved_path, "sync-pw") as m:
            assert m.sync_status()["origin_notice"] is not None
            rb = m.sync_rebind()
            _assert_no_group_key(rb, "sync_rebind")
            assert m.sync_status()["origin_notice"] is None

        # Read-only open supports sync_status and sync_import_dry_run without mutating file.
        before = open(moved_path, "rb").read()
        with mnemo.open(moved_path, "sync-pw", read_only=True) as ro:
            assert ro.sync_status() is not None
            dry = ro.sync_import_dry_run(sync_dir)
            assert dry["dry_run"] is True
        after = open(moved_path, "rb").read()
        assert before == after
    print("ok  sync: Python copy guard, new_replica, rebind, and read-only dry_run")


def test_render_wiki_parity():
    """v0.30.0 (v0300-3): render_wiki returns all 5 deterministic, timestamp-free pages."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "wiki.mnemo")
        db = mnemo.open(path, "wiki-pw", dimensions=4)
        try:
            db.remember(
                "Keep everything in one encrypted file.",
                "semantic",
                [1.0, 0.0, 0.0, 0.0],
                key="decision.storage",
                confirm=True,
            )
            db.remember(
                "Temp cache broke isolation.",
                "episodic",
                [0.0, 1.0, 0.0, 0.0],
                key="dead_end.bad-cache",
                epistemic="hypothesis",
            )
            db.flush()

            w1 = db.render_wiki()
            w2 = db.render_wiki()
            assert w1 == w2, "render_wiki must be deterministic and timestamp-free"
            assert set(w1["files"].keys()) == {
                "index.md",
                "decisions.md",
                "dead-ends.md",
                "invariants.md",
                "hypotheses.md",
            }
            assert w1["counts"]["decisions"] == 1
            assert w1["counts"]["dead_ends"] == 1
            assert w1["counts"]["hypotheses"] == 1
            assert "[Decisions](./decisions.md)" in w1["files"]["index.md"]
            assert "[[" not in w1["files"]["index.md"]
            assert "decision.storage" in w1["files"]["decisions.md"]
            assert "dead_end.bad-cache" in w1["files"]["dead-ends.md"]
            assert "mnemo confirm dead_end.bad-cache" in w1["files"]["hypotheses.md"]
        finally:
            db.close()
    print("ok  render_wiki parity")


if __name__ == "__main__":
    print(f"mnemo {mnemo.__version__}")
    test_create_remember_recall()
    test_persistence_and_reopen()
    test_close_releases_lock_and_blocks_further_use()
    test_with_block_releases_lock_on_exit()
    test_session_methods_fail_cleanly_after_db_close()
    test_embedder_callback_can_reenter_db_without_already_borrowed()
    test_background_thread_makes_progress_during_long_flush()
    test_wrong_passphrase()
    test_index_and_snapshots()
    test_delete_and_stats()
    test_export_is_encrypted()
    test_session_lifecycle()
    test_session_discard_and_context_manager()
    test_session_recall_is_agent_scoped()
    test_memories_and_dimensions()
    test_batched_cache_auto_flush_and_reopen()
    test_batched_cache_uncommitted_is_a_miss()
    test_cache_budget_evicts_lru()
    test_rekey_and_reopen_with_new_passphrase()
    test_rekey_cleanup_warning_never_fails_the_call()
    test_set_embedder_and_text_round_trip()
    test_set_embedder_dim_mismatch_rejected()
    test_set_embedder_identity_mismatch_rejected_after_reopen()
    test_set_embedder_identity_checked_without_a_manifest()
    test_set_embedder_on_read_only_handle_adopts_without_write()
    test_read_only_with_block_and_close_are_noops()
    test_remember_rejects_zero_vector()
    test_compact_file_module_fn()
    test_compact_file_with_key()
    test_rekey_to_a_passphrase_gets_full_kdf_parameters()
    test_open_without_a_passphrase_uses_the_key_sources()
    test_exception_types()
    test_recall_accepts_n_probe_n_rerank_overrides()
    test_rebuild_index_reclusters_under_current_defaults()
    test_mnemo_alias_is_as_import_only_and_wheel_ships_no_mnemo_package()
    test_history_default_slot_matches_remember_default_slot()
    test_thread_start_and_essence_continuation()
    test_commit_deltas_end_to_end()
    test_commit_deltas_validation_is_atomic()
    test_commit_deltas_text_only_facts_use_one_embed_call()
    test_thread_export_is_ingest_shape_and_round_trips()
    test_about_essence()
    test_recent()
    test_identical_keyed_rewrite_is_unchanged()
    test_author_default_agent_and_freshness()
    test_messages_post_inbox_ack()
    test_claims_and_presence()
    test_tasks()
    test_findings()
    test_visibility_freshness_and_counts()
    test_open_with_key()
    test_keyword_and_hybrid_recall_on_v9()
    test_turn_compression_knob_on_v9()
    test_recall_text_keywords_and_vector_cache_budget()
    test_query_fn_and_hybrid_recall_text()
    test_remember_supersedes_a_named_memory()
    test_builtin_embedder_offline()
    test_shared_handles_see_each_others_writes()
    test_shared_handle_waits_for_a_plain_one_then_raises_locked()
    test_shared_mode_exception_types()
    test_shared_notices_are_warned_once()
    test_shared_rekey_session_and_embedder()
    test_two_python_processes_share_a_file()
    test_merge_files()
    test_sync_folder_round_trip_and_zero_group_key_leak()
    test_sync_copy_guard_rebind_new_replica_and_dry_run()
    test_render_wiki_parity()
    from tests.test_brain_set import run_all as _run_brain_set_tests
    from tests.test_hermes_provider import run_all as _run_hermes_tests
    from tests.test_integrations import run_all as _run_integrations_tests

    _run_brain_set_tests()
    _run_integrations_tests()
    _run_hermes_tests()
    print("\nall Python binding tests passed")
