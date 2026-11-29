"""Unit and live-weight tests for Tier 1 LayaEngine."""

from __future__ import annotations

import pytest

from loom_brain.laya_engine import LayaEngine


class _FakeLayaAgent:
    def predict(self, state: dict, questions: dict) -> dict:
        assert "request" in state
        assert "routing_tier" in questions
        return {
            "model": "laya-rl-agent",
            "answers": {
                "routing_tier": {
                    "type": "choice",
                    "choice": "local_small",
                    "probabilities": {
                        "local_small": 0.91,
                        "local_medium": 0.07,
                        "frontier_reasoning": 0.02,
                    },
                    "confidence": 0.72,
                    "answer_confidence": 0.91,
                }
            },
        }


def test_laya_engine_parses_mock_agent() -> None:
    engine = LayaEngine(agent=_FakeLayaAgent())
    assert engine.is_loaded is True
    pred = engine.predict_sync([{"role": "user", "content": "Capital of France?"}])
    assert pred.tier == "local_small"
    assert pred.confidence == 0.91
    assert pred.probabilities["local_small"] == 0.91


@pytest.mark.slow_download
def test_laya_engine_real_model_inference() -> None:
    engine = LayaEngine()
    engine.load()
    assert engine.is_loaded is True
    pred = engine.predict_sync([{"role": "user", "content": "What is 2 + 2?"}])
    assert pred.tier in ("local_small", "local_medium", "frontier_reasoning")
    assert 0.0 <= pred.confidence <= 1.0
