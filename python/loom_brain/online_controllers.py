"""Production Runtime Online Research Controllers (`LOOM-RES-001` & `LOOM-RES-002`).

Shared by both `loom_brain` (opt-in online production routing via `LOOM_ENABLE_ACI=true` and
`LOOM_ENABLE_BANDIT=true`) and `loom_eval.research` (offline shift & regret experiments),
avoiding any reverse runtime dependency from `loom_brain` on `loom_eval`.
"""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from typing import Any

import numpy as np

TIERS: tuple[str, ...] = ("local_small", "local_medium", "frontier_reasoning")
TIER_RANK: dict[str, int] = {"local_small": 0, "local_medium": 1, "frontier_reasoning": 2}
RANK_TIER: dict[int, str] = {0: "local_small", 1: "local_medium", 2: "frontier_reasoning"}


@dataclass
class ACIRouterState:
    """Adaptive Conformal Inference (Gibbs & Candes, 2021) online under-routing controller."""

    alpha_target: float = 0.05
    gamma: float = 0.04
    window_size: int = 80
    alpha_t: float = 0.05
    recent_nonconformity: deque[float] | None = None
    decisions_total: int = 0
    escalations_total: int = 0
    feedback_updates_total: int = 0
    observed_under_routings: int = 0

    def __post_init__(self) -> None:
        if self.recent_nonconformity is None:
            self.recent_nonconformity = deque([0.15] * 20, maxlen=self.window_size)

    def current_threshold(self) -> float:
        assert self.recent_nonconformity is not None
        q = float(np.clip(1.0 - self.alpha_t, 0.50, 0.999))
        return float(np.quantile(np.asarray(self.recent_nonconformity, dtype=np.float64), q))

    def select_tier(self, probs: dict[str, float]) -> tuple[str, bool]:
        """Select highest-ranked tier in conformal prediction set C(x) = {t : 1 - P(t|x) <= q_hat}."""
        self.decisions_total += 1
        q_hat = self.current_threshold()
        included = [t for t, p in probs.items() if t in TIER_RANK and (1.0 - p) <= q_hat]
        if not included:
            best = max((kv for kv in probs.items() if kv[0] in TIER_RANK), key=lambda kv: kv[1])[0]
            included = [best]
        chosen = max(included, key=lambda t: TIER_RANK[t])
        argmax_tier = max((kv for kv in probs.items() if kv[0] in TIER_RANK), key=lambda kv: kv[1])[0]
        escalated = chosen != argmax_tier
        if escalated:
            self.escalations_total += 1
        return chosen, escalated

    def update(self, probs: dict[str, float], true_tier: str, chosen_tier: str) -> bool:
        """Online ACI feedback step after observing true difficulty or delayed quality signal."""
        assert self.recent_nonconformity is not None
        under_routed = TIER_RANK[chosen_tier] < TIER_RANK[true_tier]
        nonconf = 1.0 - float(probs.get(true_tier, 0.0))
        self.recent_nonconformity.append(nonconf)
        err_t = 1.0 if under_routed else 0.0
        self.alpha_t = float(np.clip(self.alpha_t + self.gamma * (self.alpha_target - err_t), 0.002, 0.45))
        self.feedback_updates_total += 1
        if under_routed:
            self.observed_under_routings += 1
        return under_routed

    def snapshot(self) -> dict[str, Any]:
        return {
            "alpha_target": self.alpha_target,
            "gamma": self.gamma,
            "alpha_t": round(self.alpha_t, 4),
            "current_q_hat": round(self.current_threshold(), 4),
            "decisions_total": self.decisions_total,
            "escalations_total": self.escalations_total,
            "feedback_updates_total": self.feedback_updates_total,
            "observed_under_routings": self.observed_under_routings,
        }


@dataclass
class DigitalTwinArmState:
    tier: str
    ewma_ttft_ms: float
    saturation_ratio: float
    base_cost_per_req: float


def default_digital_twin_states() -> dict[str, DigitalTwinArmState]:
    return {
        "local_small": DigitalTwinArmState("local_small", 45.0, 0.25, 0.00010),
        "local_medium": DigitalTwinArmState("local_medium", 140.0, 0.35, 0.00034),
        "frontier_reasoning": DigitalTwinArmState("frontier_reasoning", 520.0, 0.20, 0.00465),
    }


class LinUCBRouter:
    """Disjoint Ridge-Regression LinUCB contextual bandit over Loom inference tiers."""

    def __init__(self, arms: tuple[str, ...] = TIERS, dim: int = 8, alpha: float = 0.55) -> None:
        self.arms = arms
        self.dim = dim
        self.alpha = alpha
        self.a_mats: dict[str, np.ndarray] = {arm: np.eye(dim, dtype=np.float64) for arm in arms}
        self.b_vecs: dict[str, np.ndarray] = {arm: np.zeros(dim, dtype=np.float64) for arm in arms}
        self.arm_selections: dict[str, int] = {arm: 0 for arm in arms}
        self.updates_total: int = 0

    def select_arm(self, context: np.ndarray) -> tuple[str, dict[str, float]]:
        scores: dict[str, float] = {}
        for arm in self.arms:
            a_inv = np.linalg.inv(self.a_mats[arm])
            theta = a_inv @ self.b_vecs[arm]
            mean = float(theta @ context)
            ucb = self.alpha * float(np.sqrt(max(0.0, float(context @ a_inv @ context))))
            scores[arm] = mean + ucb
        best = max(scores.items(), key=lambda kv: kv[1])[0]
        self.arm_selections[best] = self.arm_selections.get(best, 0) + 1
        return best, scores

    def update(self, arm: str, context: np.ndarray, reward: float) -> None:
        if arm not in self.a_mats:
            return
        self.a_mats[arm] += np.outer(context, context)
        self.b_vecs[arm] += reward * context
        self.updates_total += 1

    def snapshot(self) -> dict[str, Any]:
        return {
            "alpha": self.alpha,
            "dim": self.dim,
            "arm_selections": dict(self.arm_selections),
            "updates_total": self.updates_total,
        }


def extract_bandit_context(prompt: str, twin_states: dict[str, DigitalTwinArmState]) -> np.ndarray:
    """Extract normalized 8-dim prompt + Digital-Twin operational context vector."""
    low = prompt.lower()
    words = low.split()
    n_words = len(words)
    has_code = 1.0 if any(k in low for k in ("python", "rust", "sql", "code", "function", "debug", "refactor", "test")) else 0.0
    has_proof = 1.0 if any(k in low for k in ("prove", "theorem", "byzantine", "distributed", "architecture", "derive", "formal")) else 0.0
    has_math = 1.0 if any(k in low for k in ("integral", "derivative", "matrix", "probability", "equation", "solve")) else 0.0
    avg_sat = float(np.mean([st.saturation_ratio for st in twin_states.values()])) if twin_states else 0.0
    max_ttft = (float(max(st.ewma_ttft_ms for st in twin_states.values())) / 1000.0) if twin_states else 0.0
    return np.array(
        [
            1.0,  # bias
            min(1.0, n_words / 40.0),
            has_code,
            has_proof,
            has_math,
            min(1.0, len(prompt) / 300.0),
            avg_sat,
            min(1.0, max_ttft),
        ],
        dtype=np.float64,
    )
