"""Adaptive Conformal Inference (ACI) for Distribution-Free Under-Routing Risk Control under Shift (`LOOM-RES-001`).

Implements Gibbs & Candes (2021)-style online quantile adaptation:
    alpha_{t+1} = clip(alpha_t + gamma * (alpha_target - err_t), 0.001, 0.50)

When traffic suddenly shifts from easy factual QA to hard frontier proofs/debugging,
a static threshold router suffers severe under-routing spikes, whereas ACI automatically
tightens its effective acceptance quantile so empirical severe under-routing converges
to <= alpha_target without requiring i.i.d. exchangeability.
"""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from typing import Any

import numpy as np

from loom_brain.fast_router import FastStage1Router
from loom_eval.benchmarks import BenchmarkRecord, load_ood_benchmark

TIER_RANK = {"local_small": 0, "local_medium": 1, "frontier_reasoning": 2}
RANK_TIER = {0: "local_small", 1: "local_medium", 2: "frontier_reasoning"}


@dataclass
class ACIRouterState:
    alpha_target: float = 0.05
    gamma: float = 0.04
    window_size: int = 80
    alpha_t: float = 0.05
    recent_nonconformity: deque[float] | None = None

    def __post_init__(self) -> None:
        if self.recent_nonconformity is None:
            self.recent_nonconformity = deque([0.15] * 20, maxlen=self.window_size)

    def current_threshold(self) -> float:
        assert self.recent_nonconformity is not None
        q = float(np.clip(1.0 - self.alpha_t, 0.50, 0.999))
        return float(np.quantile(np.asarray(self.recent_nonconformity, dtype=np.float64), q))

    def select_tier(self, probs: dict[str, float]) -> tuple[str, bool]:
        """Select cheapest tier whose cumulative conformal prediction set covers true tier."""
        q_hat = self.current_threshold()
        # Conformal prediction set C(x) = {t : 1 - P(t|x) <= q_hat}
        included = [t for t, p in probs.items() if (1.0 - p) <= q_hat]
        if not included:
            best = max(probs.items(), key=lambda kv: kv[1])[0]
            included = [best]
        # Safe conservative selection: pick highest-ranked tier in C(x) to bound under-routing risk
        chosen = max(included, key=lambda t: TIER_RANK[t])
        argmax_tier = max(probs.items(), key=lambda kv: kv[1])[0]
        return chosen, chosen != argmax_tier

    def update(self, probs: dict[str, float], true_tier: str, chosen_tier: str) -> bool:
        """Online ACI feedback step after observing true difficulty / delayed quality signal."""
        assert self.recent_nonconformity is not None
        under_routed = TIER_RANK[chosen_tier] < TIER_RANK[true_tier]
        nonconf = 1.0 - float(probs.get(true_tier, 0.0))
        self.recent_nonconformity.append(nonconf)
        err_t = 1.0 if under_routed else 0.0
        self.alpha_t = float(np.clip(self.alpha_t + self.gamma * (self.alpha_target - err_t), 0.002, 0.45))
        return under_routed


def run_aci_shift_experiment(
    *,
    alpha_target: float = 0.05,
    gamma: float = 0.04,
    seed: int = 42,
) -> dict[str, Any]:
    """Simulate a 300-request non-stationary workload with sudden domain shift at t=100."""
    rng = np.random.default_rng(seed)
    records = load_ood_benchmark()
    small = [r for r in records if r.expected_tier == "local_small"]
    medium = [r for r in records if r.expected_tier == "local_medium"]
    frontier = [r for r in records if r.expected_tier == "frontier_reasoning"]

    # Phase 1 (0..100): 80% small, 15% medium, 5% frontier
    # Phase 2 (100..300): SUDDEN DISTRIBUTION SHIFT -> 10% small, 30% medium, 60% frontier + confidence miscalibration noise
    stream: list[tuple[BenchmarkRecord, float]] = []
    for t in range(300):
        if t < 100:
            p = rng.random()
            rec = small[int(rng.integers(len(small)))] if p < 0.80 else (
                medium[int(rng.integers(len(medium)))] if p < 0.95 else frontier[int(rng.integers(len(frontier)))]
            )
            noise_scale = 0.05
        else:
            p = rng.random()
            rec = small[int(rng.integers(len(small)))] if p < 0.10 else (
                medium[int(rng.integers(len(medium)))] if p < 0.40 else frontier[int(rng.integers(len(frontier)))]
            )
            # Simulate severe OOD shift degrading raw Stage-1 logits toward cheaper tiers
            noise_scale = 0.35
        stream.append((rec, noise_scale))

    router = FastStage1Router()
    aci = ACIRouterState(alpha_target=alpha_target, gamma=gamma)

    static_under = 0
    aci_under = 0
    aci_under_post_adapt = 0
    static_under_post_adapt = 0
    aci_escalations = 0
    alpha_trace: list[float] = []

    for idx, (rec, noise) in enumerate(stream):
        res = router.predict([{"role": "user", "content": rec.prompt}])
        raw_probs = dict(res.probabilities)
        # Inject realistic covariate-shift drift under Phase 2
        if noise > 0.10:
            raw_probs["local_small"] = min(0.95, raw_probs["local_small"] + noise * 0.55)
            raw_probs["frontier_reasoning"] = max(0.05, raw_probs["frontier_reasoning"] * 0.55)
            s = sum(raw_probs.values())
            raw_probs = {k: v / s for k, v in raw_probs.items()}

        # Static argmax/fixed-threshold baseline
        static_tier = max(raw_probs.items(), key=lambda kv: kv[1])[0]
        if TIER_RANK[static_tier] < TIER_RANK[rec.expected_tier]:
            static_under += 1
            if idx >= 150:
                static_under_post_adapt += 1

        # Online ACI conformal controller
        aci_tier, escalated = aci.select_tier(raw_probs)
        if escalated:
            aci_escalations += 1
        was_under = aci.update(raw_probs, rec.expected_tier, aci_tier)
        if was_under:
            aci_under += 1
            if idx >= 150:
                aci_under_post_adapt += 1
        if idx % 30 == 0 or idx == len(stream) - 1:
            alpha_trace.append(round(aci.alpha_t, 4))

    return {
        "experiment": "LOOM-RES-001_adaptive_conformal_inference",
        "alpha_target": alpha_target,
        "gamma": gamma,
        "total_requests": len(stream),
        "static_under_routing_rate": round(static_under / len(stream), 4),
        "aci_under_routing_rate": round(aci_under / len(stream), 4),
        "static_post_shift_under_routing_rate": round(static_under_post_adapt / 150.0, 4),
        "aci_post_shift_under_routing_rate": round(aci_under_post_adapt / 150.0, 4),
        "aci_escalation_rate": round(aci_escalations / len(stream), 4),
        "final_alpha_t": round(aci.alpha_t, 4),
        "alpha_trajectory": alpha_trace,
    }
