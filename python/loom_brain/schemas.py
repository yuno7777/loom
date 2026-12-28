"""Pydantic v2 request and response schemas for loom_brain."""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, Field

TierName = Literal["local_small", "local_medium", "frontier_reasoning"]
DecisionSource = Literal[
    "stage0_structural",
    "fast_router_int8",
    "onnx_local",
    "routing_cache",
    "semantic_cache",
    "linucb_bandit",
    "lagrangian_dual",
    "laya_local",
    "gemini_decision_1",
    "heuristic_fallback",
    "safe_default",
]


class RoutingMetadata(BaseModel):
    """Structured prompt metadata passed by loom-proxy for structural routing features (LOOM-ML-008)."""

    estimated_prompt_tokens: int = Field(default=0, ge=0)
    turn_count: int = Field(default=1, ge=0)
    tool_count: int = Field(default=0, ge=0)
    has_response_format_schema: bool = False
    multimodal_types: list[str] = Field(default_factory=list)
    requested_model: str = "auto"


class DecideRequest(BaseModel):
    messages: list[dict[str, Any]] = Field(default_factory=list)
    has_multimodal: bool = False
    request_id: str | None = None
    session_id: str | None = None
    tenant_id: str | None = None
    temperature: float | None = None
    force_low_confidence: bool = False
    metadata: RoutingMetadata | None = None


class DecideResponse(BaseModel):
    tier: TierName
    decision_source: DecisionSource
    confidence: float = Field(ge=0.0, le=1.0)
    blocked: bool = False
    injection_probability: float = Field(default=0.0, ge=0.0, le=1.0)
    safety_action: Literal["allow", "block", "audit_header", "quarantine_no_tools"] = "allow"
    latency_ms: float = Field(default=0.0, ge=0.0)
    escalated: bool = False
    escalation_reason: str | None = None
    probabilities: dict[str, float] = Field(default_factory=dict)


class FeedbackRequest(BaseModel):
    """Online feedback payload for ACI risk control, LinUCB bandit, and Lagrangian dual updates."""

    prompt: str = Field(min_length=1)
    chosen_tier: TierName
    true_tier: TierName | None = None
    reward: float | None = Field(default=None, ge=-2.0, le=2.0)
    probabilities: dict[str, float] | None = None
    cancelled: bool = False
    retried: bool = False
    observed_cost_usd: float | None = Field(default=None, ge=0.0)
    observed_ttft_ms: float | None = Field(default=None, ge=0.0)


class FeedbackResponse(BaseModel):
    status: str = "recorded"
    aci_updated: bool = False
    aci_under_routed: bool | None = None
    aci_alpha_t: float | None = None
    bandit_updated: bool = False
    bandit_reward: float | None = None
    lagrangian_updated: bool = False
    lagrangian_lambda_cost: float | None = None
    lagrangian_lambda_latency: float | None = None
