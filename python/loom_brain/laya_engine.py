"""Tier 1 Local Fast Path powered by convaiinnovations/laya (421M ModernBERT-large)."""

from __future__ import annotations

import asyncio
import logging
import os
from dataclasses import dataclass
from typing import Any

from loom_brain.heuristics import extract_text_from_messages
from loom_brain.schemas import TierName

logger = logging.getLogger(__name__)

VALID_TIERS: tuple[TierName, ...] = (
    "local_small",
    "local_medium",
    "frontier_reasoning",
)

LAYA_ROUTING_QUESTIONS: dict[str, dict[str, Any]] = {
    "routing_tier": {
        "type": "choice",
        "instructions": (
            "Select the minimum inference tier required to answer the user request accurately."
        ),
        "criteria": {
            "local_small": (
                "Simple factual Q&A, greetings, formatting, short translations, "
                "unit conversions, or boilerplate extraction."
            ),
            "local_medium": (
                "Standard coding, SQL/Python helpers, summarization, multi-step explanations, "
                "API guides, refactoring, or structured data transformation."
            ),
            "frontier_reasoning": (
                "Complex distributed architecture design, mathematical proofs, deep debugging, "
                "multi-constraint synthesis, security audits, or nuanced strategic analysis."
            ),
        },
    }
}


@dataclass(frozen=True)
class LayaPrediction:
    tier: TierName
    confidence: float
    probabilities: dict[str, float]


def resolve_device(requested: str = "auto") -> str:
    req = requested.strip().lower()
    if req in {"cpu", "cuda", "mps"}:
        return req
    try:
        import torch

        if torch.cuda.is_available():
            return "cuda"
        if getattr(torch.backends, "mps", None) and torch.backends.mps.is_available():
            return "mps"
    except Exception:
        pass
    return "cpu"


class LayaEngine:
    """Thread-safe wrapper around `convaiinnovations/laya` loaded once at startup."""

    def __init__(
        self,
        model_id: str = "convaiinnovations/laya",
        device: str | None = None,
        agent: Any | None = None,
    ) -> None:
        self.model_id = model_id
        self.device = resolve_device(device or os.getenv("LOOM_DEVICE", "auto"))
        self._agent: Any | None = agent
        self._loaded = agent is not None

    @property
    def is_loaded(self) -> bool:
        return self._loaded and self._agent is not None

    def load(self) -> None:
        if self.is_loaded:
            return
        import laya

        logger.info("Loading Laya model %s on device=%s", self.model_id, self.device)
        self._agent = laya.load(self.model_id, device=self.device, vegaml=False)
        # Run one warmup pass at startup so first live request avoids cold-start latency
        _ = self._agent.predict({"request": "warmup"}, LAYA_ROUTING_QUESTIONS)
        self._loaded = True
        logger.info("Loaded and warmed up Laya model %s successfully", self.model_id)

    def predict_sync(self, messages: list[dict[str, Any]]) -> LayaPrediction:
        if not self.is_loaded:
            self.load()
        assert self._agent is not None

        prompt_text = extract_text_from_messages(messages)
        state = {"request": prompt_text}
        raw = self._agent.predict(state, LAYA_ROUTING_QUESTIONS)
        return self._parse_prediction(raw)

    async def predict(self, messages: list[dict[str, Any]]) -> LayaPrediction:
        return await asyncio.to_thread(self.predict_sync, messages)

    @staticmethod
    def _parse_prediction(raw: dict[str, Any]) -> LayaPrediction:
        answers = raw.get("answers", raw)
        routing = answers.get("routing_tier", {}) if isinstance(answers, dict) else {}

        choice = routing.get("choice", "local_medium")
        if choice not in VALID_TIERS:
            choice = "local_medium"

        probs_raw = routing.get("probabilities") or {}
        probs = {
            k: float(v)
            for k, v in probs_raw.items()
            if k in VALID_TIERS
        }

        # Prefer calibrated top-choice probability (`answer_confidence`) when present.
        if "answer_confidence" in routing and routing["answer_confidence"] is not None:
            conf = float(routing["answer_confidence"])
        elif probs:
            conf = max(probs.values())
        else:
            conf = float(routing.get("confidence", 0.5))

        conf = max(0.0, min(1.0, round(conf, 4)))
        return LayaPrediction(
            tier=choice,  # type: ignore[arg-type]
            confidence=conf,
            probabilities=probs,
        )
