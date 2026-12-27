"""Tier 1/2 Local Deep Classifier powered by convaiinnovations/laya (421M ModernBERT-large) with thread-safe loading & concurrency cap (LOOM-ML-003)."""

from __future__ import annotations

import asyncio
import logging
import os
import threading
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
    """Thread-safe wrapper around `convaiinnovations/laya` with single-flight load lock and concurrency semaphore."""

    def __init__(
        self,
        model_id: str = "convaiinnovations/laya",
        device: str | None = None,
        agent: Any | None = None,
        max_concurrency: int | None = None,
    ) -> None:
        self.model_id = model_id
        self.device = resolve_device(device or os.getenv("LOOM_DEVICE", "auto"))
        self._agent: Any | None = agent
        self._loaded = agent is not None
        self._load_lock = threading.Lock()
        self._max_concurrency = max_concurrency or max(
            1, int(os.getenv("LOOM_MAX_INFERENCE_CONCURRENCY", "2"))
        )
        self._semaphore: asyncio.Semaphore | None = None

    @property
    def is_loaded(self) -> bool:
        return self._loaded and self._agent is not None

    def load(self) -> None:
        if self.is_loaded:
            return
        with self._load_lock:
            if self.is_loaded:
                return
            import laya

            # Tune PyTorch intra-op threads on CPU to prevent thread oversubscription under concurrency
            if self.device == "cpu":
                try:
                    import torch

                    cpu_threads = int(os.getenv("LOOM_TORCH_THREADS", "2"))
                    torch.set_num_threads(max(1, cpu_threads))
                except Exception:
                    pass

            logger.info("Loading Laya model %s on device=%s", self.model_id, self.device)
            self._agent = laya.load(self.model_id, device=self.device, vegaml=False)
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
        if self._semaphore is None:
            self._semaphore = asyncio.Semaphore(self._max_concurrency)
        async with self._semaphore:
            return await asyncio.to_thread(self.predict_sync, messages)

    @staticmethod
    def _parse_prediction(raw: dict[str, Any]) -> LayaPrediction:
        answers = raw.get("answers", raw)
        routing = answers.get("routing_tier", {}) if isinstance(answers, dict) else {}

        choice = routing.get("choice", "local_medium")
        if choice not in VALID_TIERS:
            choice = "local_medium"

        probs_raw = routing.get("probabilities") or {}
        probs = {k: float(v) for k, v in probs_raw.items() if k in VALID_TIERS}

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
