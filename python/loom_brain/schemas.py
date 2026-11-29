"""Pydantic v2 request and response schemas for loom_brain."""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, Field

TierName = Literal["local_small", "local_medium", "frontier_reasoning"]
DecisionSource = Literal[
    "laya_local",
    "gemini_decision_1",
    "heuristic_fallback",
    "safe_default",
]


class DecideRequest(BaseModel):
    messages: list[dict[str, Any]] = Field(default_factory=list)
    has_multimodal: bool = False
    request_id: str | None = None
    force_low_confidence: bool = False


class DecideResponse(BaseModel):
    tier: TierName
    decision_source: DecisionSource
    confidence: float = Field(ge=0.0, le=1.0)
    blocked: bool = False
    injection_probability: float = Field(default=0.0, ge=0.0, le=1.0)
    latency_ms: float = Field(default=0.0, ge=0.0)
    escalated: bool = False
    escalation_reason: str | None = None
