"""AutoMix-Style Speculative Small-Model Escalation Cascade (`LOOM-RES-003`).

Compares:
1. Upfront Fast-First routing (classify prompt once -> dispatch directly to chosen tier)
2. Speculative Escalation Cascade (try `local_small` first -> run lightweight calibrated
   self-verification / quality-confidence probe -> escalate to `local_medium` or
   `frontier_reasoning` only if verifier confidence < tau)

Quantifies exact cost, quality, and tail latency trade-offs across verifier thresholds tau.
"""

from __future__ import annotations

from typing import Any

import numpy as np

from loom_brain.fast_router import FastStage1Router
from loom_eval.benchmarks import load_ood_benchmark
from loom_eval.runner import cost_per_request_usd

TIER_LATENCY_MS = {
    "local_small": 85.0,
    "local_medium": 210.0,
    "frontier_reasoning": 640.0,
}


def run_speculative_cascade_experiment(
    *,
    verifier_thresholds: tuple[float, ...] = (0.72, 0.80, 0.88),
    seed: int = 19,
) -> dict[str, Any]:
    """Compare upfront Fast-First routing against AutoMix speculative small-first cascades."""
    rng = np.random.default_rng(seed)
    records = load_ood_benchmark()
    router = FastStage1Router()

    # Baseline 1: Upfront Fast-First Stage-1 INT8 Router
    upfront_q, upfront_cost, upfront_lat = [], [], []
    for rec in records:
        pred = router.predict([{"role": "user", "content": rec.prompt}]).tier
        upfront_q.append(rec.quality_by_tier[pred])
        upfront_cost.append(cost_per_request_usd(pred, rec.input_tokens, rec.output_tokens))
        upfront_lat.append(TIER_LATENCY_MS[pred] + 0.9)

    frontier_cost_mean = float(
        np.mean([cost_per_request_usd("frontier_reasoning", r.input_tokens, r.output_tokens) for r in records])
    )

    speculative_results: list[dict[str, Any]] = []
    for tau in verifier_thresholds:
        qs, costs, lats = [], [], []
        escalations = 0
        for rec in records:
            # Stage 1: Speculative execution on local_small
            c_small = cost_per_request_usd("local_small", rec.input_tokens, rec.output_tokens)
            l_total = TIER_LATENCY_MS["local_small"]
            c_total = c_small

            # Simulated calibrated verifier score correlated with true local_small quality
            true_q_small = rec.quality_by_tier["local_small"]
            verifier_score = float(np.clip(true_q_small + rng.normal(0.0, 0.05), 0.0, 1.0))

            if verifier_score >= tau:
                final_q = true_q_small
            else:
                escalations += 1
                # Use FastStage1Router to decide whether escalation needs medium vs frontier
                esc_tier = router.predict([{"role": "user", "content": rec.prompt}]).tier
                if esc_tier == "local_small":
                    esc_tier = "local_medium"
                c_total += cost_per_request_usd(esc_tier, rec.input_tokens, rec.output_tokens)
                l_total += TIER_LATENCY_MS[esc_tier]
                final_q = rec.quality_by_tier[esc_tier]

            qs.append(final_q)
            costs.append(c_total)
            lats.append(l_total)

        mean_cost = float(np.mean(costs))
        speculative_results.append(
            {
                "verifier_threshold_tau": tau,
                "mean_quality": round(float(np.mean(qs)), 4),
                "cost_savings_vs_frontier_pct": round((1.0 - mean_cost / frontier_cost_mean) * 100.0, 2),
                "mean_latency_ms": round(float(np.mean(lats)), 1),
                "p95_latency_ms": round(float(np.percentile(lats, 95)), 1),
                "escalation_rate": round(escalations / len(records), 4),
            }
        )

    upfront_mean_cost = float(np.mean(upfront_cost))
    return {
        "experiment": "LOOM-RES-003_speculative_escalation_cascade",
        "dataset_size": len(records),
        "upfront_fast_first": {
            "mean_quality": round(float(np.mean(upfront_q)), 4),
            "cost_savings_vs_frontier_pct": round((1.0 - upfront_mean_cost / frontier_cost_mean) * 100.0, 2),
            "mean_latency_ms": round(float(np.mean(upfront_lat)), 1),
            "p95_latency_ms": round(float(np.percentile(upfront_lat, 95)), 1),
        },
        "speculative_automix_sweep": speculative_results,
    }
