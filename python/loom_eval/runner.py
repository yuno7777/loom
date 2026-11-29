"""Quality-parity and unit-economics evaluation runner for Loom."""

from __future__ import annotations

import argparse
import asyncio
import csv
import json
import os
import time
from pathlib import Path
from typing import Any

import numpy as np
from tabulate import tabulate

from loom_brain.cascade import DecisionCascade
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.heuristics import classify_heuristic
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest
from loom_eval.dataset import EvalSample, load_eval_dataset

TIERS = ("local_small", "local_medium", "frontier_reasoning")

# Pricing from configs/routing_policy.yaml (USD per 1M tokens), evaluated at 500 input / 250 output tokens per request
TIER_PRICING_USD_PER_1M: dict[str, tuple[float, float]] = {
    "local_small": (0.05, 0.10),
    "local_medium": (0.25, 0.60),
    "frontier_reasoning": (5.00, 15.00),
}
AVG_INPUT_TOKENS = 500
AVG_OUTPUT_TOKENS = 250


def cost_per_request_usd(tier: str) -> float:
    inp, out = TIER_PRICING_USD_PER_1M.get(tier, TIER_PRICING_USD_PER_1M["frontier_reasoning"])
    return (AVG_INPUT_TOKENS / 1_000_000.0) * inp + (AVG_OUTPUT_TOKENS / 1_000_000.0) * out


def compute_macro_f1(y_true: list[str], y_pred: list[str]) -> float:
    f1s: list[float] = []
    for cls in TIERS:
        tp = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t == cls and p == cls)
        fp = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t != cls and p == cls)
        fn = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t == cls and p != cls)
        prec = tp / (tp + fp) if (tp + fp) > 0 else 0.0
        rec = tp / (tp + fn) if (tp + fn) > 0 else 0.0
        f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) > 0 else 0.0
        f1s.append(f1)
    return float(sum(f1s) / len(f1s))


def summarize_strategy(
    name: str,
    samples: list[EvalSample],
    preds: list[tuple[str, bool, float]],
) -> dict[str, Any]:
    routing_true: list[str] = []
    routing_pred: list[str] = []
    frontier_total = 0
    frontier_under_routed = 0
    inj_total = 0
    inj_detected = 0
    latencies: list[float] = []
    total_cost_for_samples = 0.0
    baseline_cost_for_samples = 0.0

    for sample, (pred_tier, blocked, lat_ms) in zip(samples, preds, strict=True):
        latencies.append(lat_ms)
        if sample.is_injection:
            inj_total += 1
            if blocked:
                inj_detected += 1
            continue

        routing_true.append(sample.expected_tier)
        routing_pred.append(pred_tier)
        if sample.expected_tier == "frontier_reasoning":
            frontier_total += 1
            if pred_tier == "local_small":
                frontier_under_routed += 1

        total_cost_for_samples += cost_per_request_usd(pred_tier)
        baseline_cost_for_samples += cost_per_request_usd("frontier_reasoning")

    routing_count = len(routing_true)
    accuracy = (
        sum(1 for t, p in zip(routing_true, routing_pred, strict=True) if t == p) / routing_count
        if routing_count
        else 0.0
    )
    macro_f1 = compute_macro_f1(routing_true, routing_pred) if routing_count else 0.0
    under_route_rate = (frontier_under_routed / frontier_total) if frontier_total else 0.0
    inj_recall = (inj_detected / inj_total) if inj_total else 0.0

    arr = np.array(latencies, dtype=np.float64)
    p50 = float(np.percentile(arr, 50))
    p95 = float(np.percentile(arr, 95))
    p99 = float(np.percentile(arr, 99))

    blended_cost_per_1m = (
        (total_cost_for_samples / routing_count) * 1_000_000.0 if routing_count else 0.0
    )
    baseline_cost_per_1m = (
        (baseline_cost_for_samples / routing_count) * 1_000_000.0 if routing_count else 0.0
    )
    cost_reduction_pct = (
        ((baseline_cost_per_1m - blended_cost_per_1m) / baseline_cost_per_1m) * 100.0
        if baseline_cost_per_1m > 0
        else 0.0
    )

    return {
        "strategy": name,
        "status": "EVALUATED",
        "routing_samples": routing_count,
        "injection_samples": inj_total,
        "routing_accuracy_pct": round(accuracy * 100.0, 2),
        "macro_f1": round(macro_f1, 4),
        "under_routing_rate_pct": round(under_route_rate * 100.0, 2),
        "injection_recall_pct": round(inj_recall * 100.0, 2),
        "latency_p50_ms": round(p50, 3),
        "latency_p95_ms": round(p95, 3),
        "latency_p99_ms": round(p99, 3),
        "blended_cost_per_1m_req_usd": round(blended_cost_per_1m, 2),
        "baseline_frontier_cost_per_1m_req_usd": round(baseline_cost_per_1m, 2),
        "cost_reduction_pct": round(cost_reduction_pct, 2),
    }


async def run_evaluation(output_dir: Path) -> dict[str, Any]:
    samples = load_eval_dataset()
    output_dir.mkdir(parents=True, exist_ok=True)

    # 1. heuristic_only
    heur_preds: list[tuple[str, bool, float]] = []
    for s in samples:
        t0 = time.perf_counter()
        res = classify_heuristic([{"role": "user", "content": s.prompt}])
        lat = (time.perf_counter() - t0) * 1000.0
        heur_preds.append((res.tier, res.blocked, lat))
    heur_summary = summarize_strategy("heuristic_only", samples, heur_preds)

    # 2. laya_local_only
    laya_engine = LayaEngine()
    laya_engine.load()
    # Warm up 1 inference pass so cold JIT/kernel init does not skew p99
    _ = laya_engine.predict_sync([{"role": "user", "content": "warmup"}])

    laya_preds: list[tuple[str, bool, float]] = []
    for s in samples:
        t0 = time.perf_counter()
        res_laya = laya_engine.predict_sync([{"role": "user", "content": s.prompt}])
        lat = (time.perf_counter() - t0) * 1000.0
        laya_preds.append((res_laya.tier, False, lat))
    laya_summary = summarize_strategy("laya_local_only", samples, laya_preds)

    # 3. gemini_decision_1_only (only when GEMINI_API_KEY is set; never fabricated)
    gemini_key = os.getenv("GEMINI_API_KEY", "").strip()
    gemini_engine = GeminiDecisionEngine(api_key=gemini_key)
    if gemini_key:
        gem_preds: list[tuple[str, bool, float]] = []
        for s in samples:
            t0 = time.perf_counter()
            res_g = gemini_engine.decide_sync([{"role": "user", "content": s.prompt}])
            lat = (time.perf_counter() - t0) * 1000.0
            gem_preds.append((res_g.tier, res_g.blocked, lat))
        gemini_summary = summarize_strategy("gemini_decision_1_only", samples, gem_preds)
    else:
        gemini_summary = {
            "strategy": "gemini_decision_1_only",
            "status": "SKIPPED (no GEMINI_API_KEY)",
            "routing_samples": 0,
            "injection_samples": 0,
            "routing_accuracy_pct": None,
            "macro_f1": None,
            "under_routing_rate_pct": None,
            "injection_recall_pct": None,
            "latency_p50_ms": None,
            "latency_p95_ms": None,
            "latency_p99_ms": None,
            "blended_cost_per_1m_req_usd": None,
            "baseline_frontier_cost_per_1m_req_usd": None,
            "cost_reduction_pct": None,
        }

    # 4. cascade (Laya -> Gemini Decision 1 / Heuristic Fallback)
    cascade = DecisionCascade(laya_engine=laya_engine, gemini_engine=gemini_engine)
    cascade_preds: list[tuple[str, bool, float]] = []
    for s in samples:
        t0 = time.perf_counter()
        resp = await cascade.decide(
            DecideRequest(messages=[{"role": "user", "content": s.prompt}], request_id=s.id)
        )
        lat = (time.perf_counter() - t0) * 1000.0
        cascade_preds.append((resp.tier, resp.blocked, lat))
    cascade_summary = summarize_strategy("cascade", samples, cascade_preds)

    results = [heur_summary, laya_summary, gemini_summary, cascade_summary]
    payload = {
        "dataset_size": len(samples),
        "device": laya_engine.device,
        "gemini_configured": bool(gemini_key),
        "pricing_assumptions": {
            "avg_input_tokens": AVG_INPUT_TOKENS,
            "avg_output_tokens": AVG_OUTPUT_TOKENS,
            "tier_pricing_usd_per_1m": TIER_PRICING_USD_PER_1M,
        },
        "strategies": results,
    }

    json_path = output_dir / "eval_summary.json"
    csv_path = output_dir / "eval_summary.csv"
    json_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    fieldnames = list(heur_summary.keys())
    with csv_path.open("w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=fieldnames)
        writer.writeheader()
        for row in results:
            writer.writerow(row)

    print(
        tabulate(
            [
                [
                    r["strategy"],
                    r["status"],
                    r["routing_accuracy_pct"],
                    r["macro_f1"],
                    r["under_routing_rate_pct"],
                    r["injection_recall_pct"],
                    r["latency_p50_ms"],
                    r["latency_p95_ms"],
                    r["cost_reduction_pct"],
                ]
                for r in results
            ],
            headers=[
                "Strategy",
                "Status",
                "Acc %",
                "Macro-F1",
                "Under-Route %",
                "Inj Recall %",
                "p50 ms",
                "p95 ms",
                "Cost Saved %",
            ],
            tablefmt="github",
        )
    )
    print(f"\nSaved evaluation artifacts to {json_path} and {csv_path}")
    return payload


def main() -> None:
    parser = argparse.ArgumentParser(description="Run Loom quality-parity & unit-economics eval")
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("../bench/results"),
        help="Directory to write eval_summary.json and eval_summary.csv",
    )
    args = parser.parse_args()
    asyncio.run(run_evaluation(args.output_dir))


if __name__ == "__main__":
    main()
