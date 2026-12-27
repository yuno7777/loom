"""Tests for Milestone 4 LOOM-ML-010 multi-turn trajectory & anti-ping-pong hysteresis."""

from __future__ import annotations

import pytest

from loom_brain.cascade import DecisionCascade, UnifiedCascadeConfig
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest


@pytest.mark.asyncio
async def test_multi_turn_correction_escalates_and_hysteresis_prevents_ping_pong() -> None:
    cascade = DecisionCascade(
        laya_engine=LayaEngine(),
        gemini_engine=GeminiDecisionEngine(api_key=None),
        config=UnifiedCascadeConfig(routing_mode="fast_first", hysteresis_turns=2),
    )

    # Turn 1: trivial question -> local_small
    r1 = await cascade.decide(
        DecideRequest(
            session_id="sess-m4-1",
            messages=[{"role": "user", "content": "What is the capital of Japan?"}],
        )
    )
    assert r1.tier == "local_small"

    # Turn 2: user reports error / correction ("that code failed with KeyError, fix it")
    r2 = await cascade.decide(
        DecideRequest(
            session_id="sess-m4-1",
            messages=[
                {"role": "user", "content": "Write a tiny dict parser"},
                {"role": "assistant", "content": "d['x']"},
                {"role": "user", "content": "that code failed with KeyError, fix it"},
            ],
        )
    )
    assert r2.tier in {"local_medium", "frontier_reasoning"}
    assert r2.escalation_reason == "trajectory_correction_escalation"

    # Turn 3: brief simple follow-up stays at sticky floor (anti-ping-pong hysteresis)
    r3 = await cascade.decide(
        DecideRequest(
            session_id="sess-m4-1",
            messages=[
                {"role": "user", "content": "What is 2 + 2?"},
            ],
        )
    )
    assert r3.tier == r2.tier
    assert r3.escalation_reason == "trajectory_hysteresis_floor"

    # Turn 4: explicit topic reset releases hysteresis back to local_small
    r4 = await cascade.decide(
        DecideRequest(
            session_id="sess-m4-1",
            messages=[
                {"role": "user", "content": "New topic: what is the capital of France?"},
            ],
        )
    )
    assert r4.tier == "local_small"
    assert r4.escalation_reason == "trajectory_topic_reset"
