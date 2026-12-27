"""Unit tests for the upgraded Loom Python SDK (`LOOM-SDK-001`, `LOOM-SDK-002`)."""

from __future__ import annotations

import json

import httpx
import pytest

from loom_sdk import (
    AsyncLoomClient,
    LoomAuthError,
    LoomBudgetExceededError,
    LoomClient,
    LoomPolicyViolationError,
    LoomRateLimitError,
    LoomRequestCancelledError,
    LoomUpstreamError,
    openai_client_kwargs,
)


def _make_chat_response(
    content: str = "Tokyo",
    *,
    headers: dict[str, str] | None = None,
    tool_calls: list[dict] | None = None,
) -> httpx.Response:
    msg: dict = {"role": "assistant", "content": content}
    if tool_calls:
        msg["tool_calls"] = tool_calls
    hdrs = {
        "x-loom-cache": "MISS",
        "x-loom-tier": "local_small",
        "x-loom-decision-source": "fast_router_int8",
        "x-loom-decision-confidence": "0.9420",
        "x-loom-latency-ms": "1.234",
        "x-loom-cost-saved-usd": "0.000250",
        "x-loom-actual-cost-usd": "0.000010",
        "x-loom-decision-cost-usd": "0.000001",
        "x-loom-cost-status": "final",
        "x-request-id": "req-sdk-1",
        "traceparent": "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
    }
    if headers:
        hdrs.update(headers)
    return httpx.Response(
        200,
        json={
            "id": "chatcmpl-1",
            "model": "loom-local-small-8b",
            "choices": [{"index": 0, "message": msg, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12},
        },
        headers=hdrs,
    )


def test_sync_client_auth_extra_body_and_full_metadata() -> None:
    seen: dict = {}

    def handler(req: httpx.Request) -> httpx.Response:
        seen["auth"] = req.headers.get("authorization")
        seen["min_tier"] = req.headers.get("x-loom-min-tier")
        seen["region"] = req.headers.get("x-loom-region")
        seen["cache_control"] = req.headers.get("cache-control")
        seen["body"] = json.loads(req.content)
        return _make_chat_response(
            content="",
            tool_calls=[
                {
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "get_weather", "arguments": '{"city":"Tokyo"}'},
                }
            ],
            headers={"x-loom-tool-quarantine": "active"},
        )

    transport = httpx.MockTransport(handler)
    with LoomClient("http://loom.local", api_key="sk-secret-key", transport=transport) as client:
        resp = client.chat(
            "Weather in Tokyo?",
            temperature=0.0,
            min_tier="local_medium",
            region="us-east-1",
            cache_control="no-store",
            tools=[{"type": "function", "function": {"name": "get_weather"}}],
            seed=42,
        )

    assert seen["auth"] == "Bearer sk-secret-key"
    assert seen["min_tier"] == "local_medium"
    assert seen["region"] == "us-east-1"
    assert seen["cache_control"] == "no-store"
    assert seen["body"]["seed"] == 42
    assert len(seen["body"]["tools"]) == 1
    assert len(resp.tool_calls) == 1
    assert resp.loom.tier == "local_small"
    assert resp.loom.decision_confidence == pytest.approx(0.942)
    assert resp.loom.actual_cost_usd == pytest.approx(0.00001)
    assert resp.loom.tool_quarantine is True
    assert resp.loom.request_id == "req-sdk-1"


def test_typed_exceptions_and_transient_503_retry() -> None:
    attempts = {"count": 0}

    def retry_handler(_req: httpx.Request) -> httpx.Response:
        attempts["count"] += 1
        if attempts["count"] == 1:
            return httpx.Response(503, json={"error": {"message": "temporarily overloaded"}})
        return _make_chat_response("Recovered")

    with LoomClient(
        "http://loom.local", max_retries=2, transport=httpx.MockTransport(retry_handler)
    ) as client:
        resp = client.chat("ping")
    assert resp.content == "Recovered"
    assert attempts["count"] == 2

    cases = [
        (401, {"error": {"message": "bad key"}}, {}, LoomAuthError),
        (
            400,
            {"error": {"message": "injection", "code": "policy_violation"}},
            {},
            LoomPolicyViolationError,
        ),
        (
            429,
            {"error": {"message": "budget hit", "code": "budget_exceeded"}},
            {},
            LoomBudgetExceededError,
        ),
        (429, {"error": {"message": "too fast"}}, {"retry-after": "3.5"}, LoomRateLimitError),
        (
            499,
            {"error": {"message": "superseded", "code": "request_cancelled"}},
            {},
            LoomRequestCancelledError,
        ),
        (502, {"error": {"message": "all tiers down"}}, {}, LoomUpstreamError),
    ]
    for status, body, hdrs, exc_cls in cases:
        transport = httpx.MockTransport(
            lambda _r, s=status, b=body, h=hdrs: httpx.Response(s, json=b, headers=h)
        )
        with LoomClient("http://loom.local", max_retries=0, transport=transport) as client:
            with pytest.raises(exc_cls) as exc_info:
                client.chat("hello")
        if exc_cls is LoomRateLimitError:
            assert exc_info.value.retry_after == pytest.approx(3.5)


@pytest.mark.asyncio
async def test_async_resilient_sse_streaming_with_keepalive_and_usage() -> None:
    sse_payload = (
        ": keepalive comment\n\n"
        "data: {malformed json should be skipped}\n\n"
        'data: {"choices":[{"delta":{"content":"Hel"}}]}\n\n'
        'data: {"choices":[{"delta":{"content":"lo"}}]}\n\n'
        'data: {"choices":[],"usage":{"prompt_tokens":9,"completion_tokens":2}}\n\n'
        "data: [DONE]\n\n"
    )

    def stream_handler(_req: httpx.Request) -> httpx.Response:
        return httpx.Response(
            200,
            content=sse_payload.encode(),
            headers={
                "content-type": "text/event-stream",
                "x-loom-tier": "local_medium",
                "x-loom-cost-status": "pending",
            },
        )

    async with AsyncLoomClient(
        "http://loom.local", transport=httpx.MockTransport(stream_handler)
    ) as client:
        chunks = [c async for c in client.stream_chat("hi")]

    assert "".join(c.delta for c in chunks) == "Hello"
    assert chunks[-1].usage == {"prompt_tokens": 9, "completion_tokens": 2}
    assert chunks[-1].loom is not None
    assert chunks[-1].loom.cost_status == "pending"


def test_openai_interop_kwargs_and_explain_route() -> None:
    kw = openai_client_kwargs(
        "http://127.0.0.1:8080/", api_key="sk-test", session_id="s-1", min_tier="local_medium"
    )
    assert kw["base_url"] == "http://127.0.0.1:8080/v1"
    assert kw["api_key"] == "sk-test"
    assert kw["default_headers"]["X-Loom-Session-Id"] == "s-1"
    assert kw["default_headers"]["X-Loom-Min-Tier"] == "local_medium"

    transport = httpx.MockTransport(
        lambda _r: httpx.Response(
            200,
            json={"dry_run": True, "selected_tier": "local_small", "tier_projections": []},
        )
    )
    with LoomClient("http://loom.local", transport=transport) as client:
        explained = client.explain_route("2 + 2")
    assert explained["dry_run"] is True
    assert explained["selected_tier"] == "local_small"
