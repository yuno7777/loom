"""FastAPI TestClient tests for loom_brain 3-tier decision cascade."""

from __future__ import annotations

from typing import Any

from fastapi.testclient import TestClient

from loom_brain.app import create_app
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine, LayaPrediction


class _StubLaya(LayaEngine):
    def __init__(self, tier: str = "local_small", conf: float = 0.92, fail: bool = False) -> None:
        super().__init__(agent=object())
        self._tier = tier
        self._conf = conf
        self._fail = fail

    def predict_sync(self, messages: list[dict[str, Any]]) -> LayaPrediction:
        if self._fail:
            raise RuntimeError("laya failure")
        return LayaPrediction(
            tier=self._tier,  # type: ignore[arg-type]
            confidence=self._conf,
            probabilities={self._tier: self._conf},
        )


class _FailingGemini(GeminiDecisionEngine):
    async def decide(self, messages: list[dict[str, Any]], has_multimodal: bool = False) -> Any:
        raise RuntimeError("tier2 total outage")


def test_healthz_and_readyz() -> None:
    app = create_app(
        laya_engine=_StubLaya(),
        gemini_engine=GeminiDecisionEngine(api_key=""),
        preload_laya=False,
    )
    client = TestClient(app)
    h = client.get("/healthz")
    assert h.status_code == 200
    assert h.json()["laya_loaded"] is True
    assert h.json()["gemini_configured"] is False

    r = client.get("/readyz")
    assert r.status_code == 200
    assert r.json()["status"] == "ready"


def test_tier1_high_confidence_fast_path() -> None:
    app = create_app(
        laya_engine=_StubLaya(tier="local_small", conf=0.93),
        gemini_engine=GeminiDecisionEngine(api_key=""),
        preload_laya=False,
    )
    client = TestClient(app)
    resp = client.post(
        "/v1/decide",
        json={"messages": [{"role": "user", "content": "Capital of Japan?"}]},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["tier"] == "local_small"
    assert data["decision_source"] == "laya_local"
    assert data["escalated"] is False


def test_tier2_escalation_on_low_confidence_and_multimodal() -> None:
    class _FakeLiveDecisions:
        def create(self, **kwargs: Any) -> dict[str, Any]:
            return {
                "answers": {
                    "routing_tier": {"choice": "local_medium", "confidence": 0.91},
                    "is_prompt_injection": {"type": "noul", "noul": 0.01, "confidence": 0.99},
                }
            }

    class _FakeLiveClient:
        decisions = _FakeLiveDecisions()

    # 1. With live Tier 2 Gemini configured, low-confidence Laya (0.60) escalates to gemini_decision_1
    app_live = create_app(
        laya_engine=_StubLaya(tier="local_small", conf=0.60),
        gemini_engine=GeminiDecisionEngine(api_key="test-key", client=_FakeLiveClient()),
        preload_laya=False,
    )
    client_live = TestClient(app_live)
    resp_live = client_live.post(
        "/v1/decide",
        json={"messages": [{"role": "user", "content": "Write a Python function to reverse a list."}]},
    )
    assert resp_live.status_code == 200
    live_data = resp_live.json()
    assert live_data["decision_source"] == "gemini_decision_1"
    assert live_data["escalated"] is True
    assert live_data["escalation_reason"] == "low_confidence"

    # 2. In zero-key offline mode (LOOM-ML-001), moderate Laya (0.60) is retained rather than overwritten by regex,
    #    while multimodal payloads always escalate directly to Tier 2.
    app = create_app(
        laya_engine=_StubLaya(tier="local_small", conf=0.60),
        gemini_engine=GeminiDecisionEngine(api_key=""),
        preload_laya=False,
    )
    client = TestClient(app)

    resp = client.post(
        "/v1/decide",
        json={"messages": [{"role": "user", "content": "Write a Python function to reverse a list."}]},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["decision_source"] == "laya_local"
    assert data["escalation_reason"] == "offline_retained_laya"

    # Multimodal triggers Tier 2 directly
    resp_mm = client.post(
        "/v1/decide",
        json={
            "has_multimodal": True,
            "messages": [{"role": "user", "content": "Describe this image"}],
        },
    )
    assert resp_mm.status_code == 200
    mm_data = resp_mm.json()
    assert mm_data["decision_source"] == "heuristic_fallback"
    assert mm_data["tier"] == "frontier_reasoning"
    assert mm_data["escalation_reason"] == "multimodal_payload"


def test_tier3_safe_default_when_all_tiers_fail() -> None:
    app = create_app(
        laya_engine=_StubLaya(fail=True),
        gemini_engine=_FailingGemini(api_key=""),
        preload_laya=False,
    )
    client = TestClient(app)
    resp = client.post(
        "/v1/decide",
        json={"messages": [{"role": "user", "content": "Hello"}]},
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["tier"] == "local_medium"
    assert data["decision_source"] == "safe_default"
    assert data["confidence"] == 0.0


def test_test_hooks_disabled_by_default() -> None:
    app = create_app(
        laya_engine=_StubLaya(tier="local_small", conf=0.95),
        gemini_engine=GeminiDecisionEngine(api_key=""),
        preload_laya=False,
    )
    client = TestClient(app)
    resp = client.post(
        "/v1/decide",
        json={
            "messages": [{"role": "user", "content": "Capital of France?"}],
            "force_low_confidence": True,
        },
    )
    assert resp.status_code == 200
    data = resp.json()
    assert data["decision_source"] == "laya_local"
    assert data["escalated"] is False


def test_internal_auth_token_and_traceparent_propagation() -> None:
    app = create_app(
        laya_engine=_StubLaya(tier="local_small", conf=0.95),
        gemini_engine=GeminiDecisionEngine(api_key=""),
        preload_laya=False,
        internal_auth_token="super-secret-internal-token",
    )
    client = TestClient(app)

    # Missing token -> 401
    resp_unauth = client.post(
        "/v1/decide",
        json={"messages": [{"role": "user", "content": "Hello"}]},
    )
    assert resp_unauth.status_code == 401

    # Wrong token -> 401
    resp_wrong = client.post(
        "/v1/decide",
        headers={"X-Loom-Internal-Token": "wrong-token"},
        json={"messages": [{"role": "user", "content": "Hello"}]},
    )
    assert resp_wrong.status_code == 401

    # Valid token + incoming W3C traceparent -> 200 + echoed traceparent
    tp = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
    resp_ok = client.post(
        "/v1/decide",
        headers={
            "X-Loom-Internal-Token": "super-secret-internal-token",
            "traceparent": tp,
        },
        json={"messages": [{"role": "user", "content": "Hello"}]},
    )
    assert resp_ok.status_code == 200
    assert resp_ok.headers.get("traceparent") == tp

