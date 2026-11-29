"""Typed 2-line drop-in Python SDK for Loom (`LoomClient` and `AsyncLoomClient`)."""

from __future__ import annotations

import json
from collections.abc import AsyncIterator, Iterator
from typing import Any

import httpx
from pydantic import BaseModel, Field


class LoomMetadata(BaseModel):
    cache: str = "MISS"
    tier: str = "local_medium"
    decision_source: str = "safe_default"
    latency_ms: float = 0.0
    cost_saved_usd: float = 0.0

    @classmethod
    def from_headers(cls, headers: httpx.Headers) -> LoomMetadata:
        return cls(
            cache=headers.get("x-loom-cache", "MISS"),
            tier=headers.get("x-loom-tier", "local_medium"),
            decision_source=headers.get("x-loom-decision-source", "safe_default"),
            latency_ms=float(headers.get("x-loom-latency-ms", "0.0") or 0.0),
            cost_saved_usd=float(headers.get("x-loom-cost-saved-usd", "0.0") or 0.0),
        )


class LoomResponse(BaseModel):
    content: str
    model: str
    usage: dict[str, Any] = Field(default_factory=dict)
    loom: LoomMetadata


class LoomStreamChunk(BaseModel):
    delta: str
    finish_reason: str | None = None
    loom: LoomMetadata | None = None


def _normalize_messages(prompt_or_messages: str | list[dict[str, Any]]) -> list[dict[str, Any]]:
    if isinstance(prompt_or_messages, str):
        return [{"role": "user", "content": prompt_or_messages}]
    return prompt_or_messages


def _build_headers(
    session_id: str | None = None,
    request_id: str | None = None,
    cache_bypass: bool = False,
    extra_headers: dict[str, str] | None = None,
) -> dict[str, str]:
    headers: dict[str, str] = {"Content-Type": "application/json"}
    if session_id:
        headers["X-Loom-Session-Id"] = session_id
    if request_id:
        headers["X-Request-Id"] = request_id
    if cache_bypass:
        headers["X-Loom-Cache-Bypass"] = "true"
    if extra_headers:
        headers.update(extra_headers)
    return headers


def _parse_completion_json(data: dict[str, Any], headers: httpx.Headers) -> LoomResponse:
    choices = data.get("choices") or []
    content = ""
    if choices and isinstance(choices[0], dict):
        msg = choices[0].get("message") or {}
        content = str(msg.get("content", ""))
    return LoomResponse(
        content=content,
        model=str(data.get("model", "auto")),
        usage=dict(data.get("usage") or {}),
        loom=LoomMetadata.from_headers(headers),
    )


def _parse_sse_line(line: str, metadata: LoomMetadata) -> LoomStreamChunk | None:
    stripped = line.strip()
    if not stripped.startswith("data:"):
        return None
    payload = stripped[5:].strip()
    if not payload or payload == "[DONE]":
        return None
    obj = json.loads(payload)
    choices = obj.get("choices") or []
    if not choices:
        return None
    c0 = choices[0]
    delta = (c0.get("delta") or {}).get("content") or ""
    finish = c0.get("finish_reason")
    return LoomStreamChunk(
        delta=str(delta),
        finish_reason=finish,
        loom=metadata if finish is not None else None,
    )


class LoomClient:
    """Synchronous typed client for Loom."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8080",
        timeout: float = 30.0,
        transport: httpx.BaseTransport | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self._client = httpx.Client(
            base_url=self.base_url,
            timeout=timeout,
            transport=transport,
        )

    def close(self) -> None:
        self._client.close()

    def __enter__(self) -> LoomClient:
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()

    def chat(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        temperature: float | None = None,
        session_id: str | None = None,
        request_id: str | None = None,
        cache_bypass: bool = False,
        extra_headers: dict[str, str] | None = None,
    ) -> LoomResponse:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": False,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature

        resp = self._client.post(
            "/v1/chat/completions",
            json=body,
            headers=_build_headers(session_id, request_id, cache_bypass, extra_headers),
        )
        resp.raise_for_status()
        return _parse_completion_json(resp.json(), resp.headers)

    def stream_chat(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        temperature: float | None = None,
        session_id: str | None = None,
        request_id: str | None = None,
        cache_bypass: bool = False,
        extra_headers: dict[str, str] | None = None,
    ) -> Iterator[LoomStreamChunk]:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": True,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature

        with self._client.stream(
            "POST",
            "/v1/chat/completions",
            json=body,
            headers=_build_headers(session_id, request_id, cache_bypass, extra_headers),
        ) as resp:
            resp.raise_for_status()
            metadata = LoomMetadata.from_headers(resp.headers)
            for line in resp.iter_lines():
                chunk = _parse_sse_line(line, metadata)
                if chunk is not None:
                    yield chunk


class AsyncLoomClient:
    """Asynchronous typed client for Loom."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8080",
        timeout: float = 30.0,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self._client = httpx.AsyncClient(
            base_url=self.base_url,
            timeout=timeout,
            transport=transport,
        )

    async def aclose(self) -> None:
        await self._client.aclose()

    async def __aenter__(self) -> AsyncLoomClient:
        return self

    async def __aexit__(self, *_: Any) -> None:
        await self.aclose()

    async def chat(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        temperature: float | None = None,
        session_id: str | None = None,
        request_id: str | None = None,
        cache_bypass: bool = False,
        extra_headers: dict[str, str] | None = None,
    ) -> LoomResponse:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": False,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature

        resp = await self._client.post(
            "/v1/chat/completions",
            json=body,
            headers=_build_headers(session_id, request_id, cache_bypass, extra_headers),
        )
        resp.raise_for_status()
        return _parse_completion_json(resp.json(), resp.headers)

    async def stream_chat(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        temperature: float | None = None,
        session_id: str | None = None,
        request_id: str | None = None,
        cache_bypass: bool = False,
        extra_headers: dict[str, str] | None = None,
    ) -> AsyncIterator[LoomStreamChunk]:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": True,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature

        async with self._client.stream(
            "POST",
            "/v1/chat/completions",
            json=body,
            headers=_build_headers(session_id, request_id, cache_bypass, extra_headers),
        ) as resp:
            resp.raise_for_status()
            metadata = LoomMetadata.from_headers(resp.headers)
            async for line in resp.aiter_lines():
                chunk = _parse_sse_line(line, metadata)
                if chunk is not None:
                    yield chunk
