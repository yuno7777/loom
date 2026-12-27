"""3-Tier Decision Cascade Orchestrator: Tier 1 Laya -> Tier 2 Gemini/Heuristic -> Tier 3 Safe Default."""

from __future__ import annotations

import logging
import os
import time

from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.heuristics import (
    detect_multimodal_payload,
    detect_prompt_injection,
    extract_text_from_messages,
)
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest, DecideResponse, TierName

logger = logging.getLogger(__name__)


class DecisionCascade:
    def __init__(
        self,
        laya_engine: LayaEngine,
        gemini_engine: GeminiDecisionEngine,
        local_confidence_threshold: float | None = None,
        safe_default_tier: TierName = "local_medium",
        injection_threshold: float = 0.80,
        allow_test_hooks: bool | None = None,
    ) -> None:
        self.laya_engine = laya_engine
        self.gemini_engine = gemini_engine
        self.local_confidence_threshold = (
            local_confidence_threshold
            if local_confidence_threshold is not None
            else float(os.getenv("LOOM_LOCAL_CONFIDENCE_THRESHOLD", "0.85"))
        )
        self.safe_default_tier: TierName = safe_default_tier
        self.injection_threshold = injection_threshold
        self.allow_test_hooks = (
            allow_test_hooks
            if allow_test_hooks is not None
            else os.getenv("LOOM_ALLOW_TEST_HOOKS", "false").lower() in {"1", "true", "yes"}
        )

    async def decide(self, req: DecideRequest) -> DecideResponse:
        start = time.perf_counter()
        is_multimodal = detect_multimodal_payload(req.messages, req.has_multimodal)
        text = extract_text_from_messages(req.messages)
        suspected_injection = detect_prompt_injection(text) >= self.injection_threshold

        # Path A: Multimodal or suspected prompt injection -> direct Tier 2
        if is_multimodal or suspected_injection:
            reason = "multimodal_payload" if is_multimodal else "suspected_prompt_injection"
            try:
                t2 = await self.gemini_engine.decide(req.messages, has_multimodal=is_multimodal)
                return DecideResponse(
                    tier=t2.tier,
                    decision_source=t2.decision_source,
                    confidence=t2.confidence,
                    blocked=t2.blocked,
                    injection_probability=t2.injection_probability,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=True,
                    escalation_reason=reason,
                )
            except Exception as exc:
                logger.error("Tier 2 failed on %s: %s; returning Tier 3 safe_default", reason, exc)
                return self._safe_default(start, reason="tier2_error")

        # Path B: Tier 1 Local Laya Fast Path
        force_low = bool(req.force_low_confidence and self.allow_test_hooks)
        try:
            t1 = await self.laya_engine.predict(req.messages)
            if not force_low and t1.confidence >= self.local_confidence_threshold:
                return DecideResponse(
                    tier=t1.tier,
                    decision_source="laya_local",
                    confidence=t1.confidence,
                    blocked=False,
                    injection_probability=0.0,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=False,
                    escalation_reason=None,
                )
            escalation_reason = "forced_low_confidence" if force_low else "low_confidence"
        except Exception as exc:
            logger.warning("Tier 1 Laya inference failed (%s); escalating to Tier 2", exc)
            escalation_reason = "laya_error"

        # Path C: Tier 2 Cloud Fallback (`gemini-decision-1` or offline `heuristic_fallback`)
        try:
            t2 = await self.gemini_engine.decide(req.messages, has_multimodal=False)
            return DecideResponse(
                tier=t2.tier,
                decision_source=t2.decision_source,
                confidence=t2.confidence,
                blocked=t2.blocked,
                injection_probability=t2.injection_probability,
                latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                escalated=True,
                escalation_reason=escalation_reason,
            )
        except Exception as exc:
            logger.error("Both Tier 1 and Tier 2 failed (%s); returning Tier 3 safe_default", exc)
            return self._safe_default(start, reason="all_tiers_failed")

    def _safe_default(self, start: float, reason: str) -> DecideResponse:
        return DecideResponse(
            tier=self.safe_default_tier,
            decision_source="safe_default",
            confidence=0.0,
            blocked=False,
            injection_probability=0.0,
            latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
            escalated=True,
            escalation_reason=reason,
        )
