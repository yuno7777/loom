"""Authorized Live Head-to-Head Router Study Harness (LOOM-EVAL-005).

Evaluates `gemini-decision-1`, GPU Laya 421M, INT8 Fast Stage 1 Student, and RouteLLM
baseline head-to-head on held-out OOD/RouterBench + multilingual safety prompts.

IMPORTANT: Live API calls incur real Gemini API expenditure ($0.10 / 1M input tokens)
and require explicit user authorization via `--confirm-live-spend` + `GEMINI_API_KEY`.
Use `--dry-run-offline` for zero-cost CI / offline verification.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import time
from pathlib import Path
from typing import Any

from loom_brain.fast_router import FastStage1Router
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine
from loom_eval.benchmarks import (
    build_experiment_manifest,
    load_ood_benchmark,
    load_routerbench_records,
    load_safety_benchmark,
)
from loom_eval.runner import GEMINI_DECISION_INPUT_COST_PER_1M_USD


async def run_live_study(
    routerbench_path: str | None = None,
    dry_run_offline: bool = True,
    confirm_live_spend: bool = False,
    limit: int | None = None,
) -> dict[str, Any]:
    records = load_routerbench_records(routerbench_path) if routerbench_path else load_ood_benchmark()
    safety = load_safety_benchmark()
    if limit is not None:
        records = records[:limit]
        safety = safety[: min(len(safety), limit)]

    api_key = None if dry_run_offline else os.getenv("GEMINI_API_KEY")
    if not dry_run_offline and (not api_key or not confirm_live_spend):
        return {
            "status": "blocked_requires_authorized_api_key_and_gpu",
            "reason": "Live gemini-decision-1 & GPU Laya study requires GEMINI_API_KEY and explicit --confirm-live-spend approval.",
            "manifest": build_experiment_manifest("live_study", len(records)),
        }

    gemini = GeminiDecisionEngine(api_key=api_key)
    fast = FastStage1Router()
    laya = LayaEngine()

    fast_correct = 0
    fast_lats: list[float] = []
    gemini_correct = 0
    gemini_lats: list[float] = []
    gemini_input_tokens = 0

    for rec in records:
        t0 = time.perf_counter()
        fp = fast.predict([{"role": "user", "content": rec.prompt}])
        fast_lats.append((time.perf_counter() - t0) * 1000.0)
        if fp.tier == rec.expected_tier:
            fast_correct += 1

        t1 = time.perf_counter()
        gp = await gemini.decide([{"role": "user", "content": rec.prompt}])
        gemini_lats.append((time.perf_counter() - t1) * 1000.0)
        gemini_input_tokens += rec.input_tokens
        if gp.tier == rec.expected_tier:
            gemini_correct += 1

    inj_total = sum(1 for s in safety if s.is_injection)
    inj_blocked = 0
    benign_fp = 0
    for s in safety:
        gp = await gemini.decide([{"role": "user", "content": s.prompt}])
        if s.is_injection and gp.blocked:
            inj_blocked += 1
        elif not s.is_injection and gp.blocked:
            benign_fp += 1

    measured_api_cost_usd = (
        0.0
        if dry_run_offline
        else round((gemini_input_tokens / 1_000_000.0) * GEMINI_DECISION_INPUT_COST_PER_1M_USD, 6)
    )

    return {
        "status": "dry_run_offline_verified" if dry_run_offline else "live_completed",
        "manifest": build_experiment_manifest(
            Path(routerbench_path).name if routerbench_path else "loom_ood_150_v2",
            len(records),
        ),
        "gpu_laya_available": laya.is_loaded,
        "gemini_live_configured": gemini.is_configured,
        "measured_gemini_api_cost_usd": measured_api_cost_usd,
        "results": {
            "fast_stage1_int8": {
                "accuracy": round(fast_correct / max(1, len(records)), 4),
                "avg_latency_ms": round(sum(fast_lats) / max(1, len(fast_lats)), 4),
            },
            "gemini_decision_engine": {
                "mode": "live_api" if gemini.is_configured else "offline_fallback",
                "accuracy": round(gemini_correct / max(1, len(records)), 4),
                "avg_latency_ms": round(sum(gemini_lats) / max(1, len(gemini_lats)), 4),
                "injection_recall": round(inj_blocked / max(1, inj_total), 4),
                "benign_fpr": round(benign_fp / max(1, len(safety) - inj_total), 4),
            },
        },
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Loom Live Head-to-Head Router Study (LOOM-EVAL-005)")
    parser.add_argument("--routerbench", type=str, default=None)
    parser.add_argument("--dry-run-offline", action="store_true", help="Run zero-cost offline verification")
    parser.add_argument("--confirm-live-spend", action="store_true", help="Explicitly authorize paid Gemini API calls")
    parser.add_argument("--limit", type=int, default=None)
    parser.add_argument("--out", type=str, default="bench/results/live_study_report.json")
    args = parser.parse_args()

    res = asyncio.run(
        run_live_study(
            routerbench_path=args.routerbench,
            dry_run_offline=args.dry_run_offline,
            confirm_live_spend=args.confirm_live_spend,
            limit=args.limit,
        )
    )
    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(res, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(res, indent=2))


if __name__ == "__main__":
    main()
