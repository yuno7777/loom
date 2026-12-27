"""Post-hoc probability calibration (temperature scaling) and split conformal selective routing (LOOM-ML-007)."""

from __future__ import annotations

import math
from dataclasses import dataclass

import numpy as np

TIERS: tuple[str, ...] = ("local_small", "local_medium", "frontier_reasoning")


def softmax(logits: np.ndarray, temperature: float = 1.0) -> np.ndarray:
    t = max(1e-4, float(temperature))
    scaled = logits / t
    shifted = scaled - np.max(scaled, axis=-1, keepdims=True)
    exps = np.exp(shifted)
    return exps / np.sum(exps, axis=-1, keepdims=True)


@dataclass
class TemperatureScaler:
    """Fits a scalar temperature T > 0 minimizing NLL on held-out calibration logits."""

    temperature: float = 1.0

    def fit(self, logits: np.ndarray, labels: np.ndarray) -> TemperatureScaler:
        logits_arr = np.asarray(logits, dtype=np.float64)
        y = np.asarray(labels, dtype=np.int64)
        if len(y) == 0:
            self.temperature = 1.0
            return self

        def nll(temp: float) -> float:
            probs = softmax(logits_arr, temp)
            p_true = np.clip(probs[np.arange(len(y)), y], 1e-12, 1.0)
            return float(-np.mean(np.log(p_true)))

        # Coarse log-grid search + golden-section refinement (zero SciPy dependency)
        grid = np.exp(np.linspace(math.log(0.15), math.log(8.0), 80))
        losses = [nll(float(t)) for t in grid]
        best_idx = int(np.argmin(losses))
        lo = float(grid[max(0, best_idx - 1)])
        hi = float(grid[min(len(grid) - 1, best_idx + 1)])

        phi = (math.sqrt(5.0) - 1.0) / 2.0
        for _ in range(30):
            c = hi - phi * (hi - lo)
            d = lo + phi * (hi - lo)
            if nll(c) < nll(d):
                hi = d
            else:
                lo = c
        self.temperature = round((lo + hi) / 2.0, 6)
        return self

    def calibrate_probs(self, logits: np.ndarray) -> np.ndarray:
        return softmax(np.asarray(logits, dtype=np.float64), self.temperature)


@dataclass
class ConformalDecision:
    tier: str
    prediction_set: tuple[str, ...]
    confidence: float
    abstain_to_stage2: bool


@dataclass
class SplitConformalRouter:
    """Split conformal selective classification controlling under-routing risk at level alpha.

    Given calibrated probabilities on a held-out calibration split, computes the finite-sample
    quantile q_hat of nonconformity scores s_i = 1 - p(y_i). At inference time, builds the
    conformal prediction set C(x) = {c : 1 - p(c) <= q_hat} and selects the highest-capability
    tier inside C(x), guaranteeing empirical under-routing <= alpha under exchangeability.
    """

    alpha: float = 0.05
    q_hat: float = 0.85

    def fit(self, probs: np.ndarray, labels: np.ndarray, alpha: float | None = None) -> SplitConformalRouter:
        if alpha is not None:
            self.alpha = float(alpha)
        p = np.asarray(probs, dtype=np.float64)
        y = np.asarray(labels, dtype=np.int64)
        n = len(y)
        if n == 0:
            self.q_hat = 0.85
            return self
        scores = 1.0 - np.clip(p[np.arange(n), y], 0.0, 1.0)
        level = min(1.0, math.ceil((n + 1) * (1.0 - self.alpha)) / n)
        self.q_hat = float(np.quantile(scores, level, method="higher"))
        return self

    def decide(self, prob_vec: np.ndarray) -> ConformalDecision:
        p = np.asarray(prob_vec, dtype=np.float64)
        pred_indices = [i for i in range(len(TIERS)) if (1.0 - float(p[i])) <= self.q_hat]
        if not pred_indices:
            pred_indices = [int(np.argmax(p))]
        # Select highest-capability tier in the conformal set to bound under-routing risk <= alpha
        chosen_idx = max(pred_indices)
        pred_set = tuple(TIERS[i] for i in pred_indices)
        top_conf = float(p[chosen_idx])
        return ConformalDecision(
            tier=TIERS[chosen_idx],
            prediction_set=pred_set,
            confidence=round(top_conf, 4),
            abstain_to_stage2=len(pred_indices) > 1,
        )
