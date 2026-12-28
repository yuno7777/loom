"""Fast-First & Laya-Compatible Decision Cascade Orchestrator with Routing Cache, Shadow Mode, and Unified Policy (LOOM-ML-001, 003, 004, 006, 009, LOOM-SEC-007)."""

from __future__ import annotations

import asyncio
import hashlib
import logging
import os
import random
import re
import time
from collections import OrderedDict
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import yaml

from loom_brain.fast_router import DynamicMicroBatcher, FastStage1Router
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.heuristics import (
    classify_heuristic,
    detect_multimodal_payload,
    detect_prompt_injection_messages,
    extract_text_from_messages,
)
from loom_brain.laya_engine import LayaEngine
from loom_brain.online_controllers import (
    ACIRouterState,
    LagrangianDualRouter,
    LinUCBRouter,
    default_digital_twin_states,
    extract_bandit_context,
)
from loom_brain.schemas import (
    DecideRequest,
    DecideResponse,
    FeedbackRequest,
    FeedbackResponse,
    TierName,
)
from loom_brain.semantic_cache import GuardrailedSemanticCache

logger = logging.getLogger(__name__)

_TIER_ORDER: dict[TierName, int] = {
    "local_small": 0,
    "local_medium": 1,
    "frontier_reasoning": 2,
}
_INDEX_TO_TIER: tuple[TierName, ...] = ("local_small", "local_medium", "frontier_reasoning")

_CORRECTION_RE = re.compile(
    r"(?:keyerror|typeerror|valueerror|attributeerror|indexerror|syntaxerror|traceback|"
    r"failed with|didn['’]t work|did not work|still broken|still failing|wrong answer|"
    r"doesn['’]t compile|bug in your|fix it|fix this|try again|incorrect solution|"
    r"runtime error|assertionerror|segfault|panic:|nullpointerexception)",
    re.IGNORECASE,
)
_TOPIC_RESET_RE = re.compile(
    r"(?:new topic|unrelated question|changing the subject|switch topics|"
    r"forget previous|start fresh|completely different question)",
    re.IGNORECASE,
)


def _escalate_tier(tier: TierName) -> TierName:
    idx = min(_TIER_ORDER[tier] + 1, 2)
    return _INDEX_TO_TIER[idx]


@dataclass
class _SessionTrajectoryState:
    last_tier: TierName
    floor_tier: TierName
    sticky_turns_remaining: int
    updated_at: float


class SessionTrajectoryTracker:
    """Tracks multi-turn conversation tier history, correction-triggered escalation,
    and anti-ping-pong hysteresis to protect answer quality and KV-cache warmth (LOOM-ML-010)."""

    def __init__(
        self,
        max_sessions: int = 4096,
        ttl_secs: float = 1800.0,
        hysteresis_turns: int = 3,
    ) -> None:
        self.max_sessions = max(32, max_sessions)
        self.ttl_secs = max(30.0, ttl_secs)
        self.hysteresis_turns = max(1, hysteresis_turns)
        self._sessions: OrderedDict[str, _SessionTrajectoryState] = OrderedDict()

    @staticmethod
    def _latest_user_text(messages: list[dict[str, Any]]) -> str:
        for msg in reversed(messages):
            if str(msg.get("role", "")).strip().lower() == "user":
                content = msg.get("content", "")
                if isinstance(content, str):
                    return content
                if isinstance(content, list):
                    return " ".join(
                        str(p.get("text", ""))
                        for p in content
                        if isinstance(p, dict) and p.get("type") == "text"
                    )
        return ""

    @staticmethod
    def session_key_for(req: DecideRequest) -> str | None:
        if req.session_id and req.session_id.strip():
            return f"sid:{req.session_id.strip()}"
        # For stateless multi-turn payloads without X-Loom-Session-Id, anchor on opening prefix
        if len(req.messages) >= 3:
            prefix = extract_text_from_messages(req.messages[:2])
            if prefix:
                digest = hashlib.blake2b(prefix.encode("utf-8"), digest_size=12).hexdigest()
                return f"pfx:{digest}"
        return None

    def has_correction_signal(self, messages: list[dict[str, Any]]) -> bool:
        latest = self._latest_user_text(messages)
        return bool(latest and _CORRECTION_RE.search(latest))

    def apply(
        self,
        req: DecideRequest,
        predicted_tier: TierName,
    ) -> tuple[TierName, str | None]:
        """Applies trajectory correction escalation and anti-ping-pong hysteresis.

        Returns `(effective_tier, trajectory_reason_or_none)`.
        """
        key = self.session_key_for(req)
        latest = self._latest_user_text(messages=req.messages)
        is_correction = bool(latest and _CORRECTION_RE.search(latest))
        is_topic_reset = bool(latest and _TOPIC_RESET_RE.search(latest))
        now = time.monotonic()

        prior = self._sessions.get(key) if key else None
        if prior is not None and (now - prior.updated_at) > self.ttl_secs:
            self._sessions.pop(key, None)  # type: ignore[arg-type]
            prior = None

        has_prior_assistant = any(
            str(m.get("role", "")).strip().lower() == "assistant" for m in req.messages
        )

        effective: TierName = predicted_tier
        reason: str | None = None
        new_floor: TierName = predicted_tier
        new_sticky = 0

        if is_topic_reset:
            effective = predicted_tier
            new_floor = predicted_tier
            new_sticky = 0
            reason = "trajectory_topic_reset"
        elif is_correction and (prior is not None or has_prior_assistant):
            base_tier = prior.last_tier if prior is not None else predicted_tier
            escalated = _escalate_tier(base_tier)
            if _TIER_ORDER[escalated] > _TIER_ORDER[predicted_tier]:
                effective = escalated
            else:
                effective = predicted_tier
            new_floor = effective
            new_sticky = self.hysteresis_turns
            reason = "trajectory_correction_escalation"
        elif prior is not None:
            if prior.sticky_turns_remaining > 0 and _TIER_ORDER[predicted_tier] < _TIER_ORDER[prior.floor_tier]:
                effective = prior.floor_tier
                new_floor = prior.floor_tier
                new_sticky = prior.sticky_turns_remaining - 1
                reason = "trajectory_hysteresis_floor"
            else:
                effective = predicted_tier
                if _TIER_ORDER[predicted_tier] >= _TIER_ORDER[prior.floor_tier] and _TIER_ORDER[predicted_tier] > 0:
                    new_floor = predicted_tier
                    new_sticky = self.hysteresis_turns
                else:
                    new_floor = predicted_tier
                    new_sticky = 0
        else:
            # First observed turn in a session: if already medium/frontier, initialize sticky floor
            if _TIER_ORDER[predicted_tier] > 0:
                new_floor = predicted_tier
                new_sticky = self.hysteresis_turns

        if key is not None:
            self._sessions[key] = _SessionTrajectoryState(
                last_tier=effective,
                floor_tier=new_floor,
                sticky_turns_remaining=new_sticky,
                updated_at=now,
            )
            self._sessions.move_to_end(key)
            while len(self._sessions) > self.max_sessions:
                self._sessions.popitem(last=False)

        return effective, reason


@dataclass
class UnifiedCascadeConfig:
    version: str = "1.0"
    safety_policy_epoch: str = "1"
    local_confidence_threshold: float = 0.85
    safe_default_tier: TierName = "local_medium"
    injection_threshold: float = 0.80
    safety_action: str = "block"
    degraded_security_mode: str = "permissive_dev"
    routing_mode: str = "fast_first"  # "fast_first" | "laya_first"
    routing_cache_ttl_secs: float = 300.0
    routing_cache_max_entries: int = 4096
    shadow_enabled: bool = False
    shadow_sample_rate: float = 0.10
    hysteresis_turns: int = 3
    # Opt-in M8 online research controllers (disabled by default for zero behavior drift)
    aci_enabled: bool = False
    aci_alpha: float = 0.05
    aci_gamma: float = 0.04
    bandit_enabled: bool = False
    bandit_alpha: float = 0.55
    semantic_cache_enabled: bool = False
    semantic_cache_threshold: float = 0.90
    lagrangian_enabled: bool = False
    lagrangian_target_cost_usd: float = 0.0022
    lagrangian_target_ttft_ms: float = 300.0


def _env_truthy(name: str) -> bool:
    return os.getenv(name, "").strip().lower() in {"1", "true", "yes", "on"}


def load_unified_cascade_config(policy_path: str | None = None) -> UnifiedCascadeConfig:
    """Loads cascade settings from configs/routing_policy.yaml with environment overrides (LOOM-ML-003)."""
    cfg = UnifiedCascadeConfig()
    path_str = policy_path or os.getenv("LOOM_ROUTING_POLICY_PATH", "")
    candidates = [Path(path_str)] if path_str else [
        Path("configs/routing_policy.yaml"),
        Path("../configs/routing_policy.yaml"),
    ]
    for p in candidates:
        if p.is_file():
            try:
                raw = yaml.safe_load(p.read_text(encoding="utf-8")) or {}
                cfg.version = str(raw.get("version", cfg.version))
                cascade = raw.get("cascade") or {}
                if "local_confidence_threshold" in cascade:
                    cfg.local_confidence_threshold = float(cascade["local_confidence_threshold"])
                if cascade.get("safe_default_tier") in {"local_small", "local_medium", "frontier_reasoning"}:
                    cfg.safe_default_tier = cascade["safe_default_tier"]
                if "injection_probability_threshold" in cascade:
                    cfg.injection_threshold = float(cascade["injection_probability_threshold"])
                if "degraded_security_mode" in cascade:
                    cfg.degraded_security_mode = str(cascade["degraded_security_mode"])
                if "hysteresis_turns" in cascade:
                    cfg.hysteresis_turns = max(1, int(cascade["hysteresis_turns"]))
                cache_cfg = raw.get("cache") or {}
                if "safety_policy_epoch" in cache_cfg:
                    cfg.safety_policy_epoch = str(cache_cfg["safety_policy_epoch"])
                break
            except Exception as exc:
                logger.warning("Failed parsing routing_policy.yaml at %s (%s); using defaults", p, exc)

    # Env overrides always win
    if os.getenv("LOOM_LOCAL_CONFIDENCE_THRESHOLD"):
        cfg.local_confidence_threshold = float(os.environ["LOOM_LOCAL_CONFIDENCE_THRESHOLD"])
    if os.getenv("LOOM_ROUTING_MODE"):
        cfg.routing_mode = os.environ["LOOM_ROUTING_MODE"].strip().lower()
    if os.getenv("LOOM_SHADOW_SAMPLE_RATE"):
        cfg.shadow_sample_rate = max(0.0, min(1.0, float(os.environ["LOOM_SHADOW_SAMPLE_RATE"])))
        cfg.shadow_enabled = cfg.shadow_sample_rate > 0.0
    if os.getenv("LOOM_SAFETY_ACTION"):
        cfg.safety_action = os.environ["LOOM_SAFETY_ACTION"].strip().lower()
    if _env_truthy("LOOM_ENABLE_ACI"):
        cfg.aci_enabled = True
    if os.getenv("LOOM_ACI_ALPHA"):
        cfg.aci_alpha = max(0.005, min(0.40, float(os.environ["LOOM_ACI_ALPHA"])))
    if os.getenv("LOOM_ACI_GAMMA"):
        cfg.aci_gamma = max(0.001, min(0.25, float(os.environ["LOOM_ACI_GAMMA"])))
    if _env_truthy("LOOM_ENABLE_BANDIT"):
        cfg.bandit_enabled = True
    if os.getenv("LOOM_BANDIT_ALPHA"):
        cfg.bandit_alpha = max(0.05, min(3.0, float(os.environ["LOOM_BANDIT_ALPHA"])))
    if _env_truthy("LOOM_ENABLE_SEMANTIC_CACHE"):
        cfg.semantic_cache_enabled = True
    if os.getenv("LOOM_SEMANTIC_CACHE_THRESHOLD"):
        cfg.semantic_cache_threshold = max(0.50, min(0.99, float(os.environ["LOOM_SEMANTIC_CACHE_THRESHOLD"])))
    if _env_truthy("LOOM_ENABLE_LAGRANGIAN"):
        cfg.lagrangian_enabled = True
    if os.getenv("LOOM_TARGET_COST_USD"):
        cfg.lagrangian_target_cost_usd = max(0.00001, float(os.environ["LOOM_TARGET_COST_USD"]))
    if os.getenv("LOOM_TARGET_TTFT_MS"):
        cfg.lagrangian_target_ttft_ms = max(10.0, float(os.environ["LOOM_TARGET_TTFT_MS"]))
    return cfg


class RoutingDecisionCache:
    """Bounded TTL LRU cache exclusively for routing decisions (separate from full response cache) (LOOM-ML-006)."""

    def __init__(self, max_entries: int = 4096, ttl_secs: float = 300.0) -> None:
        self.max_entries = max(16, max_entries)
        self.ttl_secs = max(1.0, ttl_secs)
        self._store: OrderedDict[str, tuple[float, DecideResponse]] = OrderedDict()
        self.hits = 0
        self.misses = 0

    def make_key(self, policy_epoch: str, safety_epoch: str, req: DecideRequest) -> str:
        text = extract_text_from_messages(req.messages)
        meta_sig = (
            f"{req.metadata.estimated_prompt_tokens}|{req.metadata.turn_count}|"
            f"{req.metadata.tool_count}|{req.metadata.has_response_format_schema}|"
            f"{req.metadata.requested_model}"
            if req.metadata
            else "nometa"
        )
        raw = f"rc:v1|{policy_epoch}|{safety_epoch}|{req.has_multimodal}|{meta_sig}|{text}"
        return hashlib.blake2b(raw.encode("utf-8"), digest_size=16).hexdigest()

    def get(self, key: str) -> DecideResponse | None:
        item = self._store.get(key)
        if item is None:
            self.misses += 1
            return None
        expires_at, resp = item
        if time.monotonic() >= expires_at:
            self._store.pop(key, None)
            self.misses += 1
            return None
        self._store.move_to_end(key)
        self.hits += 1
        return resp

    def put(self, key: str, resp: DecideResponse) -> None:
        if resp.decision_source == "safe_default" or resp.blocked:
            return
        self._store[key] = (time.monotonic() + self.ttl_secs, resp)
        self._store.move_to_end(key)
        while len(self._store) > self.max_entries:
            self._store.popitem(last=False)


class ShadowRoutingTracker:
    """Tracks zero-latency background shadow routing comparisons (LOOM-ML-009)."""

    def __init__(self) -> None:
        self.total_evaluated = 0
        self.agreements = 0
        self.disagreements = 0
        self.agreement_matrix: dict[str, dict[str, int]] = {}
        self.cumulative_latency_delta_ms = 0.0

    def record(self, active_tier: str, shadow_tier: str, active_ms: float, shadow_ms: float) -> None:
        self.total_evaluated += 1
        if active_tier == shadow_tier:
            self.agreements += 1
        else:
            self.disagreements += 1
        row = self.agreement_matrix.setdefault(active_tier, {})
        row[shadow_tier] = row.get(shadow_tier, 0) + 1
        self.cumulative_latency_delta_ms += shadow_ms - active_ms

    def snapshot(self) -> dict[str, Any]:
        rate = (self.agreements / self.total_evaluated) if self.total_evaluated else 0.0
        avg_delta = (
            self.cumulative_latency_delta_ms / self.total_evaluated
            if self.total_evaluated
            else 0.0
        )
        return {
            "total_evaluated": self.total_evaluated,
            "agreements": self.agreements,
            "disagreements": self.disagreements,
            "agreement_rate": round(rate, 4),
            "avg_latency_delta_ms": round(avg_delta, 3),
            "agreement_matrix": self.agreement_matrix,
        }


class DecisionCascade:
    def __init__(
        self,
        laya_engine: LayaEngine,
        gemini_engine: GeminiDecisionEngine,
        local_confidence_threshold: float | None = None,
        safe_default_tier: TierName | None = None,
        injection_threshold: float | None = None,
        allow_test_hooks: bool | None = None,
        fast_router: FastStage1Router | None = None,
        routing_mode: str | None = None,
        config: UnifiedCascadeConfig | None = None,
    ) -> None:
        self.config = config or load_unified_cascade_config()
        self.laya_engine = laya_engine
        self.gemini_engine = gemini_engine
        self.fast_router = fast_router or FastStage1Router()
        self.micro_batcher = DynamicMicroBatcher(self.fast_router)
        self.routing_cache = RoutingDecisionCache(
            max_entries=self.config.routing_cache_max_entries,
            ttl_secs=self.config.routing_cache_ttl_secs,
        )
        self.trajectory = SessionTrajectoryTracker(
            hysteresis_turns=self.config.hysteresis_turns
        )
        self.shadow_tracker = ShadowRoutingTracker()
        self.aci_state = ACIRouterState(
            alpha_target=self.config.aci_alpha,
            gamma=self.config.aci_gamma,
            alpha_t=self.config.aci_alpha,
        )
        self.bandit_router = LinUCBRouter(dim=8, alpha=self.config.bandit_alpha)
        self.bandit_twin_states = default_digital_twin_states()
        self.lagrangian = LagrangianDualRouter(
            target_cost_usd=self.config.lagrangian_target_cost_usd,
            target_ttft_ms=self.config.lagrangian_target_ttft_ms,
        )
        self.semantic_cache = GuardrailedSemanticCache(
            enabled=self.config.semantic_cache_enabled,
            similarity_threshold=self.config.semantic_cache_threshold,
        )

        self.local_confidence_threshold = (
            local_confidence_threshold
            if local_confidence_threshold is not None
            else self.config.local_confidence_threshold
        )
        self.safe_default_tier: TierName = safe_default_tier or self.config.safe_default_tier
        self.injection_threshold = (
            injection_threshold
            if injection_threshold is not None
            else self.config.injection_threshold
        )
        # Preserve backward compatibility with Laya-focused unit tests if an already-loaded LayaEngine
        # was explicitly passed in without specifying routing_mode="fast_first"
        if routing_mode is not None:
            self.routing_mode = routing_mode
        elif laya_engine.is_loaded and os.getenv("LOOM_ROUTING_MODE") is None:
            self.routing_mode = "laya_first"
        else:
            self.routing_mode = self.config.routing_mode

        self.allow_test_hooks = (
            allow_test_hooks
            if allow_test_hooks is not None
            else os.getenv("LOOM_ALLOW_TEST_HOOKS", "false").lower() in {"1", "true", "yes"}
        )

    def _effective_threshold_for_tier(self, tier: TierName) -> float:
        """Asymmetric per-class thresholds: stricter before downgrading to local_small (LOOM-ML-001)."""
        base = self.local_confidence_threshold
        if tier == "frontier_reasoning":
            return min(base, 0.65)
        if tier == "local_medium":
            return min(base, 0.78)
        return base

    def _maybe_spawn_shadow(self, req: DecideRequest, active_resp: DecideResponse) -> None:
        if not self.config.shadow_enabled or self.config.shadow_sample_rate <= 0.0:
            return
        if random.random() > self.config.shadow_sample_rate:
            return

        async def _run_shadow() -> None:
            t0 = time.perf_counter()
            if self.routing_mode == "fast_first":
                h = classify_heuristic(req.messages, has_multimodal=req.has_multimodal)
                shadow_tier = h.tier
            else:
                pred = self.fast_router.predict(req.messages, req.metadata)
                shadow_tier = pred.tier
            shadow_ms = (time.perf_counter() - t0) * 1000.0
            self.shadow_tracker.record(active_resp.tier, shadow_tier, active_resp.latency_ms, shadow_ms)

        try:
            asyncio.create_task(_run_shadow())
        except RuntimeError:
            pass

    def _record_semantic_cache(self, req: DecideRequest, prompt_text: str, resp: DecideResponse) -> None:
        if not self.semantic_cache.enabled or resp.blocked or resp.decision_source == "safe_default":
            return
        has_tools = bool(req.metadata and req.metadata.tool_count > 0)
        has_schema = bool(req.metadata and req.metadata.has_response_format_schema)
        self.semantic_cache.put(
            prompt_text,
            {
                "tier": resp.tier,
                "confidence": resp.confidence,
                "probabilities": resp.probabilities,
            },
            tenant_id=(req.tenant_id or "default").strip() or "default",
            policy_epoch=f"{self.config.version}:{self.config.safety_policy_epoch}",
            temperature=req.temperature,
            has_tools=has_tools,
            has_response_format=has_schema,
        )

    def record_feedback(self, req: FeedbackRequest) -> FeedbackResponse:
        """Applies online ACI risk-control, LinUCB bandit, and Lagrangian dual updates from production feedback."""
        aci_updated = False
        aci_under: bool | None = None
        aci_alpha: float | None = None

        if self.config.aci_enabled and req.true_tier is not None:
            probs = req.probabilities
            if not probs:
                pred = self.fast_router.predict([{"role": "user", "content": req.prompt}])
                probs = pred.probabilities
            aci_under = self.aci_state.update(probs, req.true_tier, req.chosen_tier)
            aci_alpha = round(self.aci_state.alpha_t, 4)
            aci_updated = True

        bandit_updated = False
        bandit_reward: float | None = None
        if self.config.bandit_enabled:
            if req.reward is not None:
                reward = float(req.reward)
            else:
                reward = 1.0 - (0.45 if req.cancelled else 0.0) - (0.30 if req.retried else 0.0)
                if req.true_tier is not None and _TIER_ORDER[req.chosen_tier] < _TIER_ORDER[req.true_tier]:
                    reward -= 0.40
            ctx = extract_bandit_context(req.prompt, self.bandit_twin_states)
            self.bandit_router.update(req.chosen_tier, ctx, reward)
            bandit_updated = True
            bandit_reward = round(reward, 4)

        lag_updated = False
        lag_c: float | None = None
        lag_l: float | None = None
        if self.config.lagrangian_enabled and (
            req.observed_cost_usd is not None or req.observed_ttft_ms is not None
        ):
            lc, ll = self.lagrangian.update(
                observed_cost_usd=req.observed_cost_usd,
                observed_ttft_ms=req.observed_ttft_ms,
            )
            lag_updated = True
            lag_c = round(lc, 4)
            lag_l = round(ll, 6)

        return FeedbackResponse(
            status="recorded",
            aci_updated=aci_updated,
            aci_under_routed=aci_under,
            aci_alpha_t=aci_alpha,
            bandit_updated=bandit_updated,
            bandit_reward=bandit_reward,
            lagrangian_updated=lag_updated,
            lagrangian_lambda_cost=lag_c,
            lagrangian_lambda_latency=lag_l,
        )

    def research_stats(self) -> dict[str, Any]:
        """Returns live runtime telemetry for graduated M8 / Wave 4 research controllers."""
        return {
            "aci": {
                "enabled": self.config.aci_enabled,
                **self.aci_state.snapshot(),
            },
            "bandit": {
                "enabled": self.config.bandit_enabled,
                **self.bandit_router.snapshot(),
            },
            "lagrangian": {
                "enabled": self.config.lagrangian_enabled,
                **self.lagrangian.snapshot(),
            },
            "semantic_cache": {
                "enabled": self.semantic_cache.enabled,
                "similarity_threshold": self.semantic_cache.similarity_threshold,
                "lookups": self.semantic_cache.stats.lookups,
                "hits": self.semantic_cache.stats.hits,
                "misses": self.semantic_cache.stats.misses,
                "guardrail_bypasses": self.semantic_cache.stats.guardrail_bypasses,
                "bypass_reasons": dict(self.semantic_cache.stats.bypass_reasons),
            },
        }

    async def decide(self, req: DecideRequest) -> DecideResponse:
        resp = await self._decide_stateless(req)
        if resp.blocked:
            return resp
        effective_tier, traj_reason = self.trajectory.apply(req, resp.tier)
        if effective_tier != resp.tier or traj_reason is not None:
            return DecideResponse(
                tier=effective_tier,
                decision_source=resp.decision_source,
                confidence=resp.confidence,
                blocked=resp.blocked,
                injection_probability=resp.injection_probability,
                safety_action=resp.safety_action,
                latency_ms=resp.latency_ms,
                escalated=resp.escalated or (effective_tier != resp.tier),
                escalation_reason=traj_reason or resp.escalation_reason,
                probabilities=resp.probabilities,
            )
        return resp

    async def _decide_stateless(self, req: DecideRequest) -> DecideResponse:
        start = time.perf_counter()
        is_multimodal = detect_multimodal_payload(req.messages, req.has_multimodal)
        inj_prob, _ = detect_prompt_injection_messages(req.messages)
        suspected_injection = inj_prob >= self.injection_threshold
        force_low = bool(req.force_low_confidence and self.allow_test_hooks)

        # Path A: Multimodal or suspected prompt injection -> direct Tier 2
        if is_multimodal or suspected_injection:
            reason = "multimodal_payload" if is_multimodal else "suspected_prompt_injection"
            try:
                t2 = await self.gemini_engine.decide(req.messages, has_multimodal=is_multimodal)
                is_blocked = t2.blocked and self.config.safety_action == "block"
                action = (
                    self.config.safety_action
                    if t2.blocked and self.config.safety_action in {"block", "audit_header", "quarantine_no_tools"}
                    else "allow"
                )
                return DecideResponse(
                    tier=t2.tier,
                    decision_source=t2.decision_source,
                    confidence=t2.confidence,
                    blocked=is_blocked,
                    injection_probability=t2.injection_probability,
                    safety_action=action,  # type: ignore[arg-type]
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=True,
                    escalation_reason=reason,
                )
            except Exception as exc:
                logger.error("Tier 2 failed on %s: %s; returning Tier 3 safe_default", reason, exc)
                if suspected_injection and self.config.degraded_security_mode in {"balanced_prod", "strict_regulated"}:
                    return DecideResponse(
                        tier="local_small",
                        decision_source="safe_default",
                        confidence=0.0,
                        blocked=True,
                        injection_probability=inj_prob,
                        safety_action="block",
                        latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                        escalated=True,
                        escalation_reason="tier2_error_fail_closed",
                    )
                return self._safe_default(start, reason="tier2_error")

        # Separate Routing Decision Cache lookup (LOOM-ML-006)
        cache_key = self.routing_cache.make_key(
            self.config.version, self.config.safety_policy_epoch, req
        )
        prompt_text = extract_text_from_messages(req.messages)
        bypass_rc = force_low or bool(req.session_id) or self.trajectory.has_correction_signal(req.messages)
        if not bypass_rc:
            cached = self.routing_cache.get(cache_key)
            if cached is not None:
                return DecideResponse(
                    tier=cached.tier,
                    decision_source="routing_cache",
                    confidence=cached.confidence,
                    blocked=False,
                    injection_probability=0.0,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=False,
                    escalation_reason=None,
                    probabilities=cached.probabilities,
                )

            # Opt-in Guardrailed Semantic Cache lookup (runs strictly AFTER Path A safety screening!)
            if self.semantic_cache.enabled:
                sem_hit, sim_score, _ = self.semantic_cache.lookup(
                    prompt_text,
                    tenant_id=(req.tenant_id or "default").strip() or "default",
                    policy_epoch=f"{self.config.version}:{self.config.safety_policy_epoch}",
                    temperature=req.temperature,
                    has_tools=bool(req.metadata and req.metadata.tool_count > 0),
                    has_response_format=bool(req.metadata and req.metadata.has_response_format_schema),
                )
                if sem_hit is not None:
                    return DecideResponse(
                        tier=sem_hit["tier"],
                        decision_source="semantic_cache",
                        confidence=max(0.0, min(1.0, float(sim_score))),
                        blocked=False,
                        injection_probability=inj_prob,
                        latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                        escalated=False,
                        escalation_reason="semantic_cache_hit",
                        probabilities=sem_hit.get("probabilities", {}),
                    )

        # Path B1: Fast-First Hierarchical Cascade (LOOM-ML-004: Stage 0 -> Stage 1 INT8 -> Stage 2 on abstention)
        if self.routing_mode == "fast_first" and not force_low:
            fast_pred = self.fast_router.predict(req.messages, req.metadata)
            chosen_tier: TierName = fast_pred.tier
            chosen_source: str = fast_pred.decision_source
            chosen_conf: float = fast_pred.confidence
            chosen_escalated = False
            chosen_reason = fast_pred.stage0_reason

            # Opt-in LinUCB Contextual Bandit routing (never overrides Stage-0 structural floors)
            if self.config.bandit_enabled and fast_pred.stage0_reason is None:
                ctx = extract_bandit_context(prompt_text, self.bandit_twin_states)
                bandit_arm, _ = self.bandit_router.select_arm(ctx)
                chosen_tier = bandit_arm  # type: ignore[assignment]
                chosen_source = "linucb_bandit"
                chosen_conf = max(0.5, float(fast_pred.probabilities.get(chosen_tier, fast_pred.confidence)))

            # Opt-in Joint Multi-Objective Primal-Dual Lagrangian SLA Router (LOOM-V4-013)
            if self.config.lagrangian_enabled and fast_pred.stage0_reason is None and fast_pred.probabilities:
                est_toks = req.metadata.estimated_prompt_tokens if req.metadata else max(64, len(prompt_text) // 4)
                lag_tier, _ = self.lagrangian.select_tier(
                    fast_pred.probabilities, est_prompt_tokens=est_toks
                )
                chosen_tier = lag_tier  # type: ignore[assignment]
                chosen_source = "lagrangian_dual"
                chosen_conf = max(0.5, float(fast_pred.probabilities.get(chosen_tier, fast_pred.confidence)))

            # Opt-in Online ACI Conformal Risk Control safety envelope
            if self.config.aci_enabled and fast_pred.probabilities:
                aci_tier, aci_escalated = self.aci_state.select_tier(fast_pred.probabilities)
                if _TIER_ORDER[aci_tier] > _TIER_ORDER[chosen_tier]:  # type: ignore[index]
                    chosen_tier = aci_tier  # type: ignore[assignment]
                    chosen_escalated = True
                    chosen_reason = "aci_conformal_risk_bound"
                elif aci_escalated and chosen_reason is None:
                    chosen_escalated = True
                    chosen_reason = "aci_conformal_risk_bound"

            if not fast_pred.abstain_to_stage2 or (
                not self.gemini_engine.is_configured and not self.laya_engine.is_loaded
            ):
                resp = DecideResponse(
                    tier=chosen_tier,
                    decision_source=chosen_source,  # type: ignore[arg-type]
                    confidence=chosen_conf,
                    blocked=False,
                    injection_probability=inj_prob,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=chosen_escalated,
                    escalation_reason=chosen_reason,
                    probabilities=fast_pred.probabilities,
                )
                self.routing_cache.put(cache_key, resp)
                self._record_semantic_cache(req, prompt_text, resp)
                self._maybe_spawn_shadow(req, resp)
                return resp

            # Uncertain middle band: escalate to live Tier 2 (Gemini) or preloaded Laya
            if self.gemini_engine.is_configured:
                try:
                    t2 = await self.gemini_engine.decide(req.messages, has_multimodal=False)
                    resp = DecideResponse(
                        tier=t2.tier,
                        decision_source=t2.decision_source,
                        confidence=t2.confidence,
                        blocked=t2.blocked,
                        injection_probability=t2.injection_probability,
                        latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                        escalated=True,
                        escalation_reason="stage1_conformal_abstention",
                    )
                    self.routing_cache.put(cache_key, resp)
                    self._record_semantic_cache(req, prompt_text, resp)
                    self._maybe_spawn_shadow(req, resp)
                    return resp
                except Exception as exc:
                    logger.warning("Stage 2 Gemini failed on abstention (%s); keeping Stage 1 prediction", exc)

            if self.laya_engine.is_loaded:
                try:
                    t1 = await self.laya_engine.predict(req.messages)
                    resp = DecideResponse(
                        tier=t1.tier,
                        decision_source="laya_local",
                        confidence=t1.confidence,
                        blocked=False,
                        injection_probability=inj_prob,
                        latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                        escalated=True,
                        escalation_reason="stage1_conformal_abstention",
                        probabilities=t1.probabilities,
                    )
                    self.routing_cache.put(cache_key, resp)
                    self._record_semantic_cache(req, prompt_text, resp)
                    self._maybe_spawn_shadow(req, resp)
                    return resp
                except Exception as exc:
                    logger.warning("Stage 2 Laya failed on abstention (%s); keeping Stage 1 prediction", exc)

            resp = DecideResponse(
                tier=chosen_tier,
                decision_source=chosen_source,  # type: ignore[arg-type]
                confidence=chosen_conf,
                blocked=False,
                injection_probability=inj_prob,
                latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                escalated=chosen_escalated,
                escalation_reason=chosen_reason,
                probabilities=fast_pred.probabilities,
            )
            self.routing_cache.put(cache_key, resp)
            self._record_semantic_cache(req, prompt_text, resp)
            return resp

        # Path B2: Laya-First Cascade with LOOM-ML-001 Fix (NEVER discard valid Laya output for regex heuristics when offline!)
        laya_pred = None
        try:
            t1 = await self.laya_engine.predict(req.messages)
            laya_pred = t1
            threshold = self._effective_threshold_for_tier(t1.tier)
            if not force_low and t1.confidence >= threshold:
                resp = DecideResponse(
                    tier=t1.tier,
                    decision_source="laya_local",
                    confidence=t1.confidence,
                    blocked=False,
                    injection_probability=0.0,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=False,
                    escalation_reason=None,
                    probabilities=t1.probabilities,
                )
                self.routing_cache.put(cache_key, resp)
                self._maybe_spawn_shadow(req, resp)
                return resp

            # LOOM-ML-001 (P0): When Tier 2 Gemini is NOT configured (zero-key offline mode),
            # do NOT discard a valid calibrated Laya prediction for weaker regex heuristics
            # unless test hook explicitly forced escalation OR Laya confidence is degenerate (<0.45)!
            if not force_low and not self.gemini_engine.is_configured and t1.confidence >= 0.45:
                resp = DecideResponse(
                    tier=t1.tier,
                    decision_source="laya_local",
                    confidence=t1.confidence,
                    blocked=False,
                    injection_probability=0.0,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=False,
                    escalation_reason="offline_retained_laya",
                    probabilities=t1.probabilities,
                )
                self.routing_cache.put(cache_key, resp)
                self._maybe_spawn_shadow(req, resp)
                return resp

            escalation_reason = "forced_low_confidence" if force_low else "low_confidence"
        except Exception as exc:
            logger.warning("Tier 1 Laya inference failed (%s); escalating to Tier 2", exc)
            escalation_reason = "laya_error"

        # Path C: Tier 2 Cloud Fallback (`gemini-decision-1` or offline `heuristic_fallback`)
        try:
            t2 = await self.gemini_engine.decide(req.messages, has_multimodal=False)
            resp = DecideResponse(
                tier=t2.tier,
                decision_source=t2.decision_source,
                confidence=t2.confidence,
                blocked=t2.blocked,
                injection_probability=t2.injection_probability,
                latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                escalated=True,
                escalation_reason=escalation_reason,
            )
            self.routing_cache.put(cache_key, resp)
            self._maybe_spawn_shadow(req, resp)
            return resp
        except Exception as exc:
            if laya_pred is not None:
                return DecideResponse(
                    tier=laya_pred.tier,
                    decision_source="laya_local",
                    confidence=laya_pred.confidence,
                    blocked=False,
                    injection_probability=0.0,
                    latency_ms=round((time.perf_counter() - start) * 1000.0, 3),
                    escalated=True,
                    escalation_reason="tier2_failed_kept_laya",
                )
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
