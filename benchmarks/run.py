#!/usr/bin/env python3
"""Unified CLI for MNemo public repeatable benchmarks (Track A + Track B + Track C).

Examples:
  # Fast offline CI smoke check (<15s, zero network, zero model download; Track A + Track C)
  python3 benchmarks/run.py --smoke --mnemo-bin mnemo/target/debug/mnemo

  # Full Track A + Track C benchmark (built-in 384-dim embedder, zero API keys)
  python3 benchmarks/run.py --full --output benchmarks/results/v0.29.0-apple-m1-pro.json

  # Standalone Track C longitudinal fact-age & competing-value evaluation (zero API keys)
  python3 benchmarks/run.py --track c --smoke

  # Optional Track B public MIT LongMemEval-S retrieval-only evaluation
  python3 benchmarks/run.py --longmemeval --output benchmarks/results/v0.29.0-longmemeval-apple-m1-pro.json
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import platform
import subprocess
import sys
from typing import Any, Dict, Optional

# Ensure repo root is importable when invoked as `python3 benchmarks/run.py`.
_REPO_ROOT = Path(__file__).resolve().parent.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from benchmarks.baselines import _find_mnemo_bin, run_track_a
from benchmarks.corpus import DEFAULT_SEED, build_track_a_corpus
from benchmarks.track_c import AGE_BUCKETS, run_track_c


def _collect_environment(mnemo_bin: str) -> Dict[str, Any]:
    """Capture sanitized hardware/OS/git/version metadata (ZERO usernames or hostnames)."""
    git_sha = "unknown"
    try:
        git_sha = subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=_REPO_ROOT,
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except Exception:
        pass

    mnemo_ver = "unknown"
    try:
        mnemo_ver = subprocess.check_output(
            [mnemo_bin, "--version"], text=True, stderr=subprocess.DEVNULL
        ).strip()
    except Exception:
        pass

    py_mnemo_ver = "not-installed"
    try:
        import mnemo_engine  # type: ignore

        py_mnemo_ver = getattr(mnemo_engine, "__version__", "unknown")
    except Exception:
        pass

    chip = platform.processor() or platform.machine()
    ram_gb: Optional[float] = None
    if sys.platform == "darwin":
        try:
            chip = subprocess.check_output(
                ["sysctl", "-n", "machdep.cpu.brand_string"], text=True
            ).strip()
        except Exception:
            pass
        try:
            mem_bytes = int(
                subprocess.check_output(["sysctl", "-n", "hw.memsize"], text=True).strip()
            )
            ram_gb = round(mem_bytes / (1024**3), 1)
        except Exception:
            pass
    elif sys.platform.startswith("linux"):
        try:
            with open("/proc/meminfo", encoding="utf-8") as f:
                for line in f:
                    if line.startswith("MemTotal:"):
                        kb = int(line.split()[1])
                        ram_gb = round(kb / (1024**2), 1)
                        break
        except Exception:
            pass

    load_avg: Optional[list[float]] = None
    try:
        load_avg = [round(x, 2) for x in os.getloadavg()]
    except Exception:
        pass

    return {
        "timestamp_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git_sha": git_sha,
        "mnemo_cli_version": mnemo_ver,
        "mnemo_python_version": py_mnemo_ver,
        "os": f"{platform.system()} {platform.release()}",
        "arch": platform.machine(),
        "cpu": chip,
        "cpu_cores": os.cpu_count(),
        "ram_gb": ram_gb,
        "python_version": platform.python_version(),
        "load_average_1m_5m_15m": load_avg,
    }


def _assert_no_nans(obj: Any, path: str = "root") -> None:
    """Recursively verify zero NaN/Inf floats and zero local home path leaks."""
    if isinstance(obj, float):
        if math.isnan(obj) or math.isinf(obj):
            raise ValueError(f"Non-finite float at {path}: {obj}")
    elif isinstance(obj, str):
        for bad in ("/Users/", "/home/"):
            if bad in obj and "/Users/<user>" not in obj and "/home/<user>" not in obj:
                raise ValueError(f"Literal local home path leaked at {path}: {obj!r}")
    elif isinstance(obj, dict):
        for k, v in obj.items():
            _assert_no_nans(v, f"{path}.{k}")
    elif isinstance(obj, list):
        for idx, v in enumerate(obj):
            _assert_no_nans(v, f"{path}[{idx}]")


def _render_markdown(payload: Dict[str, Any]) -> str:
    lines: list[str] = []
    env = payload.get("environment", {})
    lines.append("# MNemo Public Benchmark Summary")
    lines.append("")
    lines.append(
        f"- **Date (UTC):** {env.get('timestamp_utc')} | **Git SHA:** `{env.get('git_sha')}` | "
        f"**CLI:** `{env.get('mnemo_cli_version')}` | **CPU:** {env.get('cpu')} ({env.get('cpu_cores')} cores, {env.get('ram_gb')} GB RAM)"
    )
    lines.append("")

    if "track_a" in payload:
        ta = payload["track_a"]
        lines.append(f"## Track A: {ta['name']} (`{ta['mode']}`, seed `{ta['seed']}`)")
        lines.append("")
        lines.append(
            "| Baseline | Sem R@5 | Sem MRR | ID R@1 | ID R@5 | Latest-Truth@1 | Stale-Leak | [Unknown] Abs | False-Abs | Disk (B/rec) |"
        )
        lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
        order = [
            "claude_md",
            "markdown_ripgrep",
            "sqlite_fts5",
            "sqlite_cosine",
            "sqlite_fts5_cosine_rrf",
            "mnemo",
        ]
        for bname in order:
            b = ta["baselines"][bname]
            sl = b["slices"]
            lines.append(
                f"| `{bname}` "
                f"| {sl['semantic_paraphrase']['r_at_5']:.3f} "
                f"| {sl['semantic_paraphrase']['mrr']:.3f} "
                f"| {sl['exact_identifier']['r_at_1']:.3f} "
                f"| {sl['exact_identifier']['r_at_5']:.3f} "
                f"| {sl['decision_supersession']['r_at_1']:.3f} "
                f"| {sl['decision_supersession']['stale_leak_rate']:.3f} "
                f"| {sl['abstention']['unknown_abstention_rate']:.3f} "
                f"| {sl['abstention']['false_abstention_rate']:.3f} "
                f"| {b['bytes_per_record']:.1f} |"
            )
        lines.append("")
        ml = ta["baselines"]["mnemo"]["latency"]
        mc = ta["baselines"]["mnemo"]["compact_turn_folding"]
        lines.append(
            f"- **MNemo warm handle (pre-embedded):** p50={ml['warm_handle'].get('warm_handle_preembedded_p50_ms')}ms, "
            f"p95={ml['warm_handle'].get('warm_handle_preembedded_p95_ms')}ms"
        )
        if "warm_handle_with_embed_p50_ms" in ml["warm_handle"]:
            lines.append(
                f"- **MNemo warm handle (with built-in embed):** p50={ml['warm_handle']['warm_handle_with_embed_p50_ms']}ms, "
                f"p95={ml['warm_handle']['warm_handle_with_embed_p95_ms']}ms"
            )
        lines.append(
            f"- **PreToolUse unanchored no-op:** p50={ml['pre_tool_use']['unanchored_noop_p50_ms']}ms, "
            f"p95={ml['pre_tool_use']['unanchored_noop_p95_ms']}ms | "
            f"**Anchored hit:** p50={ml['pre_tool_use']['anchored_hit_p50_ms']}ms ({ml['pre_tool_use']['guardrail_payload_bytes']}B)"
        )
        lines.append(
            f"- **Compact turn-folding:** {mc['record_reduction_pct']}% record reduction "
            f"({mc['records_before_compact']} -> {mc['records_after_compact']} records, "
            f"{mc['folded_marker_turns']} marker turns folded), "
            f"{mc['disk_savings_pct']}% disk change "
            f"({mc['bytes_before_compact']}B -> {mc['bytes_after_compact']}B)"
        )
        lines.append("")

    if "track_b" in payload:
        tb = payload["track_b"]
        ds = tb["dataset"]
        lines.append(
            f"## Track B: {tb['name']} ({ds['evaluated_questions']}/{ds['total_questions_in_file']} questions)"
        )
        lines.append("")
        lines.append(
            "| System | Overall R@5 | Overall MRR | Single-Sess R@5 | Multi-Sess R@5 | Temporal R@5 | Know-Update R@5 | Abs AUROC |"
        )
        lines.append("|---|---:|---:|---:|---:|---:|---:|---:|")
        for sname in ("sqlite_fts5", "sqlite_cosine", "sqlite_fts5_cosine_rrf", "mnemo"):
            s = tb["systems"][sname]
            cats = s["categories"]
            def _r5(k: str) -> str:
                return f"{cats[k]['r_at_5']:.3f}" if k in cats else "-"
            ov = cats.get("overall_answerable", {"r_at_5": 0.0, "mrr": 0.0})
            lines.append(
                f"| `{sname}` | {ov['r_at_5']:.3f} | {ov['mrr']:.3f} "
                f"| {_r5('single-session')} | {_r5('multi-session')} "
                f"| {_r5('temporal-reasoning')} | {_r5('knowledge-update')} "
                f"| {s['abstention_separation']['score_auroc']:.3f} |"
            )
        lines.append("")

    if "track_c" in payload:
        tc = payload["track_c"]
        lines.append(
            f"## Track C: {tc['name']} (`{tc['mode']}`, seed `{tc['seed']}`, {tc['elapsed_secs']}s)"
        )
        lines.append("")
        lines.append(f"> {tc['methodology']}")
        lines.append("")
        lines.append(
            "| Baseline | Single R@1 | Single R@5 | Competing Latest-Truth@1 | Competing R@5 | Competing Stale-Leak | 0-3m Leak | 3-12m Leak | 1-2y Leak | 2y+ Leak |"
        )
        lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
        order = [
            "claude_md",
            "markdown_ripgrep",
            "sqlite_fts5",
            "sqlite_cosine",
            "sqlite_fts5_cosine_rrf",
            "mnemo",
        ]
        for bname in order:
            b = tc["baselines"][bname]
            sv = b["overall"]["single_value"]
            cv = b["overall"]["competing_value"]
            bb = b["by_age_bucket"]
            lines.append(
                f"| `{bname}` "
                f"| {sv['latest_truth_at_1']:.3f} "
                f"| {sv['r_at_5']:.3f} "
                f"| {cv['latest_truth_at_1']:.3f} "
                f"| {cv['r_at_5']:.3f} "
                f"| {cv['stale_leak_rate']:.3f} "
                f"| {bb['0-3m']['competing_value']['stale_leak_rate']:.3f} "
                f"| {bb['3-12m']['competing_value']['stale_leak_rate']:.3f} "
                f"| {bb['1-2y']['competing_value']['stale_leak_rate']:.3f} "
                f"| {bb['2y+']['competing_value']['stale_leak_rate']:.3f} |"
            )
        lines.append("")

    return "\n".join(lines)


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="MNemo public repeatable benchmark suite (Track A + Track B + Track C)."
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--smoke",
        action="store_true",
        help="Fast offline CI self-test (<15s, deterministic hash embedder, zero downloads).",
    )
    mode.add_argument(
        "--full",
        action="store_true",
        help="Full Track A + Track C benchmark using built-in 384-dim embedder (zero API keys).",
    )
    parser.add_argument(
        "--track",
        choices=("a", "b", "c", "all"),
        default=None,
        help="Select benchmark track (`a`, `b`, `c`, or `all` = Track A + Track C; default runs A + C).",
    )
    parser.add_argument(
        "--longmemeval",
        action="store_true",
        help="Run optional Track B retrieval-only LongMemEval-S benchmark.",
    )
    parser.add_argument(
        "--longmemeval-file",
        type=str,
        default=None,
        help="Path to local longmemeval_s_cleaned.json (avoids HTTPS download).",
    )
    parser.add_argument(
        "--max-questions",
        type=int,
        default=None,
        help="Optional deterministic stratified question cap for Track B.",
    )
    parser.add_argument(
        "--mnemo-bin",
        type=str,
        default=None,
        help="Path to mnemo CLI binary (auto-detected if omitted).",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=DEFAULT_SEED,
        help=f"Deterministic RNG seed (default: {DEFAULT_SEED}).",
    )
    parser.add_argument(
        "--output",
        type=str,
        default=None,
        help="Write full machine-readable JSON results to this path.",
    )
    parser.add_argument(
        "--markdown",
        type=str,
        default=None,
        help="Write a Markdown summary table to this path.",
    )
    args = parser.parse_args(argv)

    run_b = args.longmemeval or args.track == "b"
    if args.track == "a":
        run_a, run_c = True, False
    elif args.track == "c":
        run_a, run_c = False, True
    elif args.track == "b":
        run_a, run_c = False, False
    elif args.track == "all":
        run_a, run_c = True, True
    else:
        # Default (including --smoke and --full): run Track A + Track C unless --longmemeval only.
        run_a = args.smoke or args.full or (not run_b)
        run_c = args.smoke or args.full or (not run_b)

    if args.smoke and run_b:
        parser.error("--smoke is strictly offline and cannot be combined with --longmemeval / --track b")

    bin_path = _find_mnemo_bin(args.mnemo_bin)
    payload: Dict[str, Any] = {
        "schema": "mnemo-benchmarks/v1",
        "environment": _collect_environment(bin_path),
    }

    if run_a:
        corpus = build_track_a_corpus(seed=args.seed, smoke=args.smoke)
        track_a = run_track_a(corpus, smoke=args.smoke, mnemo_bin=bin_path)
        payload["track_a"] = track_a

        # Sanity invariants (enforced in both --smoke and --full).
        mnemo_sl = track_a["baselines"]["mnemo"]["slices"]
        assert len(track_a["baselines"]) == 6, "expected all 6 baselines"
        assert mnemo_sl["decision_supersession"]["stale_leak_rate"] == 0.0, (
            f"mnemo leaked superseded versions: {mnemo_sl['decision_supersession']}"
        )
        assert mnemo_sl["abstention"]["unknown_abstention_rate"] == 1.0, (
            f"mnemo failed [Unknown] abstention: {mnemo_sl['abstention']}"
        )
        assert mnemo_sl["abstention"]["false_abstention_rate"] == 0.0, (
            f"mnemo falsely abstained on anchored fact: {mnemo_sl['abstention']}"
        )

    if run_c:
        track_c = run_track_c(seed=args.seed, smoke=args.smoke)
        payload["track_c"] = track_c

        # Track C sanity invariants (all 6 baselines, all 4 buckets, zero mnemo stale leaks).
        assert len(track_c["baselines"]) == 6, "expected all 6 baselines in Track C"
        for bname in (
            "claude_md",
            "markdown_ripgrep",
            "sqlite_fts5",
            "sqlite_cosine",
            "sqlite_fts5_cosine_rrf",
            "mnemo",
        ):
            assert bname in track_c["baselines"], f"missing Track C baseline {bname}"
            for bucket in AGE_BUCKETS:
                assert bucket in track_c["baselines"][bname]["by_age_bucket"]
        mnemo_c = track_c["baselines"]["mnemo"]
        assert mnemo_c["overall"]["competing_value"]["stale_leak_rate"] == 0.0, (
            f"mnemo leaked superseded values in Track C: {mnemo_c['overall']['competing_value']}"
        )

    if run_b:
        from benchmarks.longmemeval import run_track_b_longmemeval

        payload["track_b"] = run_track_b_longmemeval(
            local_file=args.longmemeval_file,
            max_questions=args.max_questions,
            seed=args.seed,
            smoke=False,
        )

    _assert_no_nans(payload)

    md = _render_markdown(payload)
    print(md)

    if args.output:
        out_p = Path(args.output)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(payload, indent=2, sort_keys=False) + "\n", encoding="utf-8")
        print(f"Wrote JSON results to {out_p}")

    if args.markdown:
        md_p = Path(args.markdown)
        md_p.parent.mkdir(parents=True, exist_ok=True)
        md_p.write_text(md + "\n", encoding="utf-8")
        print(f"Wrote Markdown summary to {md_p}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
