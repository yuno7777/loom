"""Online Contextual Bandit Router (`LinUCB` + Digital-Twin Model State) (`LOOM-RES-002`).

Learns per-tier quality-cost-latency rewards directly from implicit production feedback
signals (session cancellations, retry/failover events, multi-turn corrections) while
incorporating real-time Digital-Twin endpoint health features (EWMA TTFT, saturation).
"""

from __future__ import annotations

from typing import Any

import numpy as np

from loom_brain.online_controllers import (
    DigitalTwinArmState,
    LinUCBRouter,
    extract_bandit_context,
)
from loom_eval.benchmarks import TIERS, load_ood_benchmark
from loom_eval.runner import cost_per_request_usd

__all__ = [
    "DigitalTwinArmState",
    "LinUCBRouter",
    "extract_bandit_context",
    "run_contextual_bandit_experiment",
]


def run_contextual_bandit_experiment(
    *,
    cost_weight: float = 0.25,
    latency_weight: float = 0.08,
    rounds: int = 450,
    seed: int = 7,
) -> dict[str, Any]:
    """Evaluate online LinUCB cumulative reward & regret vs static always-medium and oracle."""
    rng = np.random.default_rng(seed)
    records = load_ood_benchmark()

    twin_states = {
        "local_small": DigitalTwinArmState("local_small", 45.0, 0.25, cost_per_request_usd("local_small", 450, 220)),
        "local_medium": DigitalTwinArmState("local_medium", 140.0, 0.35, cost_per_request_usd("local_medium", 450, 220)),
        "frontier_reasoning": DigitalTwinArmState("frontier_reasoning", 520.0, 0.20, cost_per_request_usd("frontier_reasoning", 450, 220)),
    }
    max_cost = twin_states["frontier_reasoning"].base_cost_per_req

    bandit = LinUCBRouter(dim=8, alpha=0.55)
    bandit_rewards: list[float] = []
    oracle_rewards: list[float] = []
    always_frontier_rewards: list[float] = []
    arm_counts = {t: 0 for t in TIERS}

    for step in range(rounds):
        rec = records[int(rng.integers(len(records)))]
        # Mild time-varying Digital-Twin latency fluctuation on local_small
        twin_states["local_small"].ewma_ttft_ms = 45.0 + (80.0 if 200 <= step <= 260 else 0.0)
        ctx = extract_bandit_context(rec.prompt, twin_states)

        def _true_reward(tier: str, cur_rec: Any = rec) -> float:
            q = cur_rec.quality_by_tier[tier]
            c_norm = twin_states[tier].base_cost_per_req / max_cost
            l_norm = twin_states[tier].ewma_ttft_ms / 1000.0
            # Implicit feedback penalty: 499 cancel/correction probability increases sharply when quality < 0.7
            implicit_penalty = 0.25 if q < 0.70 else 0.0
            return q - cost_weight * c_norm - latency_weight * l_norm - implicit_penalty

        chosen, _ = bandit.select_arm(ctx)
        arm_counts[chosen] += 1
        r_bandit = _true_reward(chosen)
        # Noisy implicit online feedback observation
        observed = float(np.clip(r_bandit + rng.normal(0.0, 0.02), -1.0, 1.5))
        bandit.update(chosen, ctx, observed)

        r_oracle = max(_true_reward(t) for t in TIERS)
        r_frontier = _true_reward("frontier_reasoning")

        bandit_rewards.append(r_bandit)
        oracle_rewards.append(r_oracle)
        always_frontier_rewards.append(r_frontier)

    early_regret = float(np.mean(np.array(oracle_rewards[:100]) - np.array(bandit_rewards[:100])))
    late_regret = float(np.mean(np.array(oracle_rewards[-150:]) - np.array(bandit_rewards[-150:])))

    return {
        "experiment": "LOOM-RES-002_linucb_contextual_bandit",
        "rounds": rounds,
        "early_mean_regret": round(early_regret, 4),
        "late_mean_regret": round(late_regret, 4),
        "regret_reduction_pct": round((1.0 - late_regret / max(early_regret, 1e-6)) * 100.0, 2),
        "bandit_mean_reward": round(float(np.mean(bandit_rewards[-150:])), 4),
        "always_frontier_mean_reward": round(float(np.mean(always_frontier_rewards[-150:])), 4),
        "oracle_mean_reward": round(float(np.mean(oracle_rewards[-150:])), 4),
        "arm_selection_counts": arm_counts,
    }
