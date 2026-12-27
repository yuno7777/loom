"""Joint Multi-Objective Lagrangian Router (`LOOM-RES-004`).

Jointly optimizes Quality, Cost Budget, Latency SLO, and KV-Cache Prefix Affinity via
online primal-dual Lagrangian optimization:

    tier* = argmax_k [ Q_hat(x, k) - lambda_c * C(x, k) - lambda_l * max(0, L_eff(x, k) - SLO) ]

where effective latency `L_eff(x, k)` accounts for KV-cache prefill speedup when the
conversation prefix matches a warm replica, and dual multipliers (`lambda_c`, `lambda_l`)
update online via projected subgradient ascent to enforce both target cost budget and
latency SLO simultaneously.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

import numpy as np

from loom_eval.benchmarks import TIERS, load_ood_benchmark
from loom_eval.runner import cost_per_request_usd

BASE_LATENCY_MS = {
    "local_small": 70.0,
    "local_medium": 180.0,
    "frontier_reasoning": 540.0,
}


@dataclass
class LagrangianRouter:
    cost_budget_per_req_usd: float = 0.0022
    latency_slo_ms: float = 300.0
    lambda_cost: float = 120.0
    lambda_latency: float = 0.0005
    step_cost: float = 40.0
    step_latency: float = 0.0002
    kv_prefill_speedup: float = 0.45  # 45% latency reduction when warm KV prefix hits
    kv_cost_discount: float = 0.35    # 35% input token discount on warm KV prefix hit

    def score_tiers(
        self,
        quality_estimates: dict[str, float],
        input_tokens: int,
        output_tokens: int,
        kv_warm_tier: str | None = None,
    ) -> tuple[str, dict[str, float]]:
        scores: dict[str, float] = {}
        for tier in TIERS:
            q = quality_estimates[tier]
            raw_c = cost_per_request_usd(tier, input_tokens, output_tokens)
            raw_l = BASE_LATENCY_MS[tier]
            if kv_warm_tier == tier:
                eff_c = raw_c * (1.0 - self.kv_cost_discount)
                eff_l = raw_l * (1.0 - self.kv_prefill_speedup)
            else:
                eff_c = raw_c
                eff_l = raw_l
            slo_excess = max(0.0, eff_l - self.latency_slo_ms)
            scores[tier] = q - self.lambda_cost * eff_c - self.lambda_latency * slo_excess
        chosen = max(scores.items(), key=lambda kv: kv[1])[0]
        return chosen, scores

    def dual_update(self, realized_cost: float, realized_latency_ms: float) -> None:
        self.lambda_cost = float(
            np.clip(
                self.lambda_cost + self.step_cost * (realized_cost - self.cost_budget_per_req_usd),
                0.0,
                2000.0,
            )
        )
        self.lambda_latency = float(
            np.clip(
                self.lambda_latency + self.step_latency * (realized_latency_ms - self.latency_slo_ms) / 100.0,
                0.0,
                0.05,
            )
        )


def run_lagrangian_ablation_experiment(seed: int = 11) -> dict[str, Any]:
    """Compare Quality-only, Cost-only, and Joint Quality+Cost+Latency+KV Lagrangian routing."""
    rng = np.random.default_rng(seed)
    records = load_ood_benchmark()

    # Assign 50% of prompts a warm KV-cache prefix on local_medium or local_small
    warm_tiers: list[str | None] = []
    for rec in records:
        if rng.random() < 0.50:
            warm_tiers.append("local_medium" if rec.expected_tier != "local_small" else "local_small")
        else:
            warm_tiers.append(None)

    def _eval_policy(name: str, mode: str) -> dict[str, Any]:
        router = LagrangianRouter()
        qs, costs, lats, kv_hits, slo_violations = [], [], [], 0, 0
        for rec, warm in zip(records, warm_tiers, strict=True):
            if mode == "quality_only":
                chosen = "frontier_reasoning"
            elif mode == "cost_only":
                chosen = "local_small"
            elif mode == "lagrangian_no_kv":
                chosen, _ = router.score_tiers(rec.quality_by_tier, rec.input_tokens, rec.output_tokens, None)
            else:
                chosen, _ = router.score_tiers(rec.quality_by_tier, rec.input_tokens, rec.output_tokens, warm)

            raw_c = cost_per_request_usd(chosen, rec.input_tokens, rec.output_tokens)
            raw_l = BASE_LATENCY_MS[chosen]
            hit = warm == chosen
            if hit:
                kv_hits += 1
                eff_c = raw_c * (1.0 - router.kv_cost_discount)
                eff_l = raw_l * (1.0 - router.kv_prefill_speedup)
            else:
                eff_c = raw_c
                eff_l = raw_l

            if mode.startswith("lagrangian"):
                router.dual_update(eff_c, eff_l)

            qs.append(rec.quality_by_tier[chosen])
            costs.append(eff_c)
            lats.append(eff_l)
            if eff_l > router.latency_slo_ms:
                slo_violations += 1

        return {
            "policy": name,
            "mean_quality": round(float(np.mean(qs)), 4),
            "mean_cost_usd": round(float(np.mean(costs)), 6),
            "mean_latency_ms": round(float(np.mean(lats)), 1),
            "slo_violation_rate": round(slo_violations / len(records), 4),
            "kv_affinity_hit_rate": round(kv_hits / len(records), 4),
        }

    return {
        "experiment": "LOOM-RES-004_joint_lagrangian_multi_objective",
        "cost_budget_usd": 0.0022,
        "latency_slo_ms": 300.0,
        "ablations": [
            _eval_policy("Always Frontier (Quality-Only)", "quality_only"),
            _eval_policy("Always Small (Cost-Only)", "cost_only"),
            _eval_policy("Lagrangian (Quality+Cost+SLO, no KV)", "lagrangian_no_kv"),
            _eval_policy("Lagrangian Joint (Quality+Cost+SLO+KV)", "lagrangian_kv"),
        ],
    }
