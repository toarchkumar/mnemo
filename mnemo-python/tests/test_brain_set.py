"""v0.25.0 Python BrainSet binding tests (federated recall, :ro refusal, :rw write,
degraded missing attachment, and unbound primary)."""

from __future__ import annotations

import os
import tempfile

import mnemo_engine


PW = "v0250-py-brain-set-pw"


def _embed_4d(texts: list[str]) -> list[list[float]]:
    out = []
    for t in texts:
        low = t.lower()
        if "release" in low:
            out.append([1.0, 0.0, 0.0, 0.0])
        elif "indent" in low or "style" in low:
            out.append([0.0, 1.0, 0.0, 0.0])
        else:
            out.append([0.0, 0.0, 1.0, 0.0])
    return out


def _make_brain(path: str, dims: int, rows: list[tuple[str, str, list[float]]]) -> None:
    db = mnemo_engine.open(path, PW, dimensions=dims)
    for text, kind, vec in rows:
        db.remember(text, kind, vec)
    db.flush()
    db.close()


def test_federated_recall_embed_once_and_brain_filter() -> None:
    with tempfile.TemporaryDirectory() as td:
        primary = os.path.join(td, "primary.mnemo")
        personal = os.path.join(td, "personal.mnemo")
        legacy = os.path.join(td, "legacy8d.mnemo")

        _make_brain(
            primary,
            4,
            [("Primary release plan: tag v0.25.0", "semantic", [1.0, 0.0, 0.0, 0.0])],
        )
        _make_brain(
            personal,
            4,
            [("Personal release checklist preference", "semantic", [1.0, 0.0, 0.0, 0.0])],
        )
        _make_brain(
            legacy,
            8,
            [
                (
                    "Legacy 8-dim release checklist note",
                    "semantic",
                    [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                )
            ],
        )

        calls = {"n": 0}

        def counting_embed(texts: list[str]) -> list[list[float]]:
            calls["n"] += 1
            return _embed_4d(texts)

        with mnemo_engine.BrainSet(primary, PW) as bs:
            bs.set_embedder(counting_embed, "test-4d", 4)
            bs.attach("personal", personal, mode="ro", passphrase=PW)
            bs.attach("legacy", legacy, mode="ro", passphrase=PW)

            hits = bs.recall_text("release checklist", top_k=10)
            assert calls["n"] == 1, f"expected embed-once, got {calls['n']} calls"
            assert len(hits) == 3, hits
            assert hits[0]["brain"] == "primary"
            assert hits[0]["brain_mode"] == "rw"
            assert hits[0]["lexical_fallback"] is False

            by_brain = {h["brain"]: h for h in hits}
            assert by_brain["personal"]["brain_mode"] == "ro"
            assert by_brain["personal"]["lexical_fallback"] is False
            assert by_brain["legacy"]["lexical_fallback"] is True
            assert by_brain["legacy"]["score"] <= 0.65 + 1e-6

            # Brain filter with max_bytes returns budgeted dict shape.
            budgeted = bs.recall_text("release checklist", top_k=5, max_bytes=200, brain="personal")
            assert isinstance(budgeted, dict)
            assert len(budgeted["hits"]) == 1
            assert budgeted["hits"][0]["brain"] == "personal"


def test_ro_refusal_and_rw_strict_single_brain_write() -> None:
    with tempfile.TemporaryDirectory() as td:
        primary = os.path.join(td, "primary.mnemo")
        ro_path = os.path.join(td, "playbook.mnemo")
        rw_path = os.path.join(td, "personal.mnemo")

        _make_brain(primary, 4, [])
        _make_brain(ro_path, 4, [("Playbook rule", "semantic", [1.0, 0.0, 0.0, 0.0])])
        _make_brain(rw_path, 4, [])

        with mnemo_engine.BrainSet(primary, PW) as bs:
            bs.set_embedder(_embed_4d, "test-4d", 4)
            bs.attach("playbook", ro_path, mode="ro", passphrase=PW)
            bs.attach("personal", rw_path, mode="rw", passphrase=PW)

            # Writing to `:ro` raises ReadOnlyError and NEVER falls back to primary.
            try:
                bs.remember_text("must fail", brain="playbook")
                raise AssertionError("expected ReadOnlyError on :ro attachment")
            except mnemo_engine.ReadOnlyError:
                pass

            st_before = bs.status()
            assert st_before["primary"]["count"] == 0

            # Writing to `:rw` writes strictly to personal, leaving primary untouched.
            written_id = bs.remember_text("Personal indent style", kind="semantic", brain="personal")
            assert isinstance(written_id, str) and len(written_id) == 26

            st_after = bs.status()
            assert st_after["primary"]["count"] == 0
            pers = [a for a in st_after["attached"] if a["alias"] == "personal"][0]
            assert pers["healthy"] is True
            assert pers["mode"] == "rw"
            assert pers["count"] == 1


def test_degraded_missing_attachment_and_unbound_primary() -> None:
    with tempfile.TemporaryDirectory() as td:
        personal = os.path.join(td, "personal.mnemo")
        missing = os.path.join(td, "missing.mnemo")

        _make_brain(
            personal,
            4,
            [("Personal release style note", "semantic", [1.0, 0.0, 0.0, 0.0])],
        )

        with mnemo_engine.BrainSet(None) as bs:
            bs.set_embedder(_embed_4d, "test-4d", 4)
            bs.attach("personal", personal, mode="ro", passphrase=PW)
            bs.attach("missing", missing, mode="ro", passphrase=PW)

            st = bs.status()
            assert st["primary"]["bound"] is False
            assert st["primary"]["healthy"] is False
            by_alias = {a["alias"]: a for a in st["attached"]}
            assert by_alias["personal"]["healthy"] is True
            assert by_alias["personal"]["count"] == 1
            assert by_alias["missing"]["healthy"] is False
            assert by_alias["missing"]["degraded_reason"]

            # Unbound primary still recalls read-only from healthy attached brains.
            hits = bs.recall_text("release style", top_k=5)
            assert len(hits) == 1
            assert hits[0]["brain"] == "personal"

            # Writing to unbound primary fails cleanly.
            try:
                bs.remember_text("cannot write to unbound primary")
                raise AssertionError("expected error writing to unbound primary")
            except mnemo_engine.InvalidArgumentError:
                pass


def test_rb025_3_tilde_same_dim_fallback_and_embedder_mismatch() -> None:
    with tempfile.TemporaryDirectory() as td:
        old_home = os.environ.get("HOME")
        old_userprofile = os.environ.get("USERPROFILE")
        os.environ["HOME"] = td
        os.environ["USERPROFILE"] = td
        try:
            mnemo_dir = os.path.join(td, ".mnemo")
            os.makedirs(mnemo_dir, exist_ok=True)
            primary_abs = os.path.join(td, "primary.mnemo")
            personal_abs = os.path.join(mnemo_dir, "personal.mnemo")

            # Primary uses model-a (4d); personal uses model-b (SAME 4d dims, DIFFERENT name!).
            with mnemo_engine.open(primary_abs, PW, dimensions=4) as db:
                db.set_embedder(_embed_4d, name="model-a", dimensions=4)
                db.remember_text("Primary project deployment note", "semantic")
                db.flush()

            with mnemo_engine.open(personal_abs, PW, dimensions=4) as db:
                db.set_embedder(_embed_4d, name="model-b", dimensions=4)
                db.remember_text("Personal deployment formatting preference", "semantic")
                db.flush()

            # 1. `~/` expansion in BrainSet(primary_path) and .attach("personal", "~/...")
            with mnemo_engine.BrainSet("~/primary.mnemo", PW) as bs:
                bs.set_embedder(_embed_4d, "model-a", 4)
                bs.attach("personal", "~/.mnemo/personal.mnemo", mode="rw", passphrase=PW)

                res = bs.recall_text("deployment", top_k=10, max_bytes=8192)
                by_brain = {h["brain"]: h for h in res["hits"]}
                assert "primary" in by_brain and "personal" in by_brain, res
                assert by_brain["primary"]["lexical_fallback"] is False, res
                assert by_brain["personal"]["lexical_fallback"] is True, res
                assert by_brain["personal"]["score"] <= 0.65 + 1e-6, res

                # 2. `remember_text` against personal (model-b) using model-a MUST raise EmbedderMismatchError!
                try:
                    bs.remember_text("must fail mismatch", brain="personal")
                    raise AssertionError("expected EmbedderMismatchError on same-dim model mismatch")
                except mnemo_engine.EmbedderMismatchError:
                    pass

            # 3. Same-dim different-model fallback with UNBOUND primary (`BrainSet(None)`):
            with mnemo_engine.BrainSet(None) as bs_unbound:
                bs_unbound.set_embedder(_embed_4d, "model-a", 4)
                bs_unbound.attach("personal", "~/.mnemo/personal.mnemo", mode="ro", passphrase=PW)
                res_u = bs_unbound.recall_text("formatting preference", top_k=5, max_bytes=8192)
                assert len(res_u["hits"]) == 1, res_u
                assert res_u["hits"][0]["brain"] == "personal"
                assert res_u["hits"][0]["lexical_fallback"] is True, res_u
                assert res_u["hits"][0]["score"] <= 0.65 + 1e-6, res_u
        finally:
            if old_home is None:
                os.environ.pop("HOME", None)
            else:
                os.environ["HOME"] = old_home
            if old_userprofile is None:
                os.environ.pop("USERPROFILE", None)
            else:
                os.environ["USERPROFILE"] = old_userprofile


def run_all() -> None:
    test_federated_recall_embed_once_and_brain_filter()
    test_ro_refusal_and_rw_strict_single_brain_write()
    test_degraded_missing_attachment_and_unbound_primary()
    test_rb025_3_tilde_same_dim_fallback_and_embedder_mismatch()


if __name__ == "__main__":
    run_all()
    print("all BrainSet Python tests passed")
