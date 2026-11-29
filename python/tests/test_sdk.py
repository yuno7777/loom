"""Tests for typed LoomClient and AsyncLoomClient SDKs."""

from __future__ import annotations

import httpx
import pytest
import respx

from loom_sdk import AsyncLoomClient, LoomClient

SAMPLE_HEADERS = {
    "x-loom-cache": "MISS",
    "x-loom-tier": "local_small",
    "x-loom-decision-source": "laya_local",
    "x-loom-latency-ms": "1.234",
    "x-loom-cost-saved-usd": "0.000450",
}

SAMPLE_BODY = {
    "id": "chatcmpl-123",
    "object": "chat.completion",
    "model": "loom-local-small-8b",
    "choices": [
        {
            "index": 0,
            "message": {"role": "assistant", "content": "Raft achieves consensus via leader election."},
            "finish_reason": "stop",
        }
    ],
    "usage": {"prompt_tokens": 12, "completion_tokens": 10, "total_tokens": 22},
}


@respx.mock
def test_sync_client_chat_and_header_parsing() -> None:
    respx.post("http://127.0.0.1:8080/v1/chat/completions").mock(
        return_value=httpx.Response(200, json=SAMPLE_BODY, headers=SAMPLE_HEADERS)
    )

    with LoomClient("http://127.0.0.1:8080") as client:
        resp = client.chat("Explain Raft consensus in 1 sentence.")

    assert resp.content == "Raft achieves consensus via leader election."
    assert resp.model == "loom-local-small-8b"
    assert resp.loom.cache == "MISS"
    assert resp.loom.tier == "local_small"
    assert resp.loom.decision_source == "laya_local"
    assert resp.loom.latency_ms == 1.234
    assert resp.loom.cost_saved_usd == 0.000450


@respx.mock
def test_sync_client_sse_streaming() -> None:
    sse_payload = (
        'data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"hello "},"finish_reason":null}]}\n\n'
        'data: {"id":"1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"world"},"finish_reason":"stop"}]}\n\n'
        "data: [DONE]\n\n"
    )
    respx.post("http://127.0.0.1:8080/v1/chat/completions").mock(
        return_value=httpx.Response(
            200,
            content=sse_payload.encode(),
            headers={**SAMPLE_HEADERS, "content-type": "text/event-stream"},
        )
    )

    with LoomClient("http://127.0.0.1:8080") as client:
        chunks = list(client.stream_chat("Say hello"))

    assert "".join(c.delta for c in chunks) == "hello world"
    assert chunks[-1].finish_reason == "stop"
    assert chunks[-1].loom is not None
    assert chunks[-1].loom.tier == "local_small"


@pytest.mark.asyncio
@respx.mock
async def test_async_client_chat() -> None:
    respx.post("http://127.0.0.1:8080/v1/chat/completions").mock(
        return_value=httpx.Response(200, json=SAMPLE_BODY, headers=SAMPLE_HEADERS)
    )

    async with AsyncLoomClient("http://127.0.0.1:8080") as client:
        resp = await client.chat("Explain Raft consensus.")

    assert resp.loom.tier == "local_small"
    assert resp.usage["total_tokens"] == 22
