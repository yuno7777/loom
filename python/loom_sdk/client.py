"""Typed Python SDK for Loom (`LoomClient`, `AsyncLoomClient`, typed errors, and OpenAI interop)."""

from __future__ import annotations

import asyncio
import json
import os
import random
import time
from collections.abc import AsyncIterator, Iterator
from typing import Any

import httpx
from pydantic import BaseModel, Field


class LoomError(Exception):
    """Base exception for all Loom SDK errors."""

    def __init__(
        self,
        message: str,
        *,
        status_code: int | None = None,
        error_code: str | None = None,
        request_id: str | None = None,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.status_code = status_code
        self.error_code = error_code
        self.request_id = request_id


class LoomAuthError(LoomError):
    """Raised on HTTP 401/403 authentication or RBAC failures."""


class LoomPolicyViolationError(LoomError):
    """Raised when a prompt is blocked by Loom safety / prompt-injection enforcement (HTTP 400)."""


class LoomBudgetExceededError(LoomError):
    """Raised when tenant hard budget caps are exceeded (HTTP 402/429 budget_exceeded)."""


class LoomRateLimitError(LoomError):
    """Raised when per-tenant RPM/TPM rate limits are exceeded (HTTP 429)."""

    def __init__(
        self,
        message: str,
        *,
        retry_after: float | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(message, **kwargs)
        self.retry_after = retry_after


class LoomRequestCancelledError(LoomError):
    """Raised when a request is superseded by a newer request on the same session (HTTP 499)."""


class LoomUpstreamError(LoomError):
    """Raised when upstream tiers fail or exhaust failover chains (HTTP 502/503/504)."""


class LoomMetadata(BaseModel):
    cache: str = "MISS"
    cache_layer: str | None = None
    tier: str = "local_medium"
    decision_source: str = "safe_default"
    decision_confidence: float | None = None
    escalation_reason: str | None = None
    latency_ms: float = 0.0
    cost_saved_usd: float = 0.0
    actual_cost_usd: float = 0.0
    decision_cost_usd: float = 0.0
    cost_status: str = "final"
    request_id: str | None = None
    traceparent: str | None = None
    budget_action: str | None = None
    tool_quarantine: bool = False

    @classmethod
    def from_headers(cls, headers: httpx.Headers) -> LoomMetadata:
        def _opt_float(name: str) -> float | None:
            raw = headers.get(name)
            if not raw:
                return None
            try:
                return float(raw)
            except ValueError:
                return None

        return cls(
            cache=headers.get("x-loom-cache", "HIDDEN" if "x-loom-tier" in headers else "MISS"),
            cache_layer=headers.get("x-loom-cache-layer"),
            tier=headers.get("x-loom-tier", "local_medium"),
            decision_source=headers.get("x-loom-decision-source", "safe_default"),
            decision_confidence=_opt_float("x-loom-decision-confidence"),
            escalation_reason=headers.get("x-loom-escalation-reason"),
            latency_ms=_opt_float("x-loom-latency-ms") or 0.0,
            cost_saved_usd=_opt_float("x-loom-cost-saved-usd") or 0.0,
            actual_cost_usd=_opt_float("x-loom-actual-cost-usd") or 0.0,
            decision_cost_usd=_opt_float("x-loom-decision-cost-usd") or 0.0,
            cost_status=headers.get("x-loom-cost-status", "final"),
            request_id=headers.get("x-request-id"),
            traceparent=headers.get("traceparent"),
            budget_action=headers.get("x-loom-budget-action"),
            tool_quarantine=headers.get("x-loom-tool-quarantine") == "active",
        )


class LoomResponse(BaseModel):
    content: str
    model: str
    usage: dict[str, Any] = Field(default_factory=dict)
    tool_calls: list[dict[str, Any]] = Field(default_factory=list)
    finish_reason: str | None = None
    raw: dict[str, Any] = Field(default_factory=dict)
    loom: LoomMetadata


class LoomStreamChunk(BaseModel):
    delta: str = ""
    tool_calls: list[dict[str, Any]] = Field(default_factory=list)
    finish_reason: str | None = None
    usage: dict[str, Any] | None = None
    loom: LoomMetadata | None = None


def _normalize_messages(prompt_or_messages: str | list[dict[str, Any]]) -> list[dict[str, Any]]:
    if isinstance(prompt_or_messages, str):
        return [{"role": "user", "content": prompt_or_messages}]
    return prompt_or_messages


def _resolve_api_key(api_key: str | None) -> str | None:
    if api_key is not None:
        return api_key.strip() or None
    env_key = os.getenv("LOOM_API_KEY", "").strip()
    return env_key or None


def _build_headers(
    api_key: str | None = None,
    session_id: str | None = None,
    request_id: str | None = None,
    cache_bypass: bool = False,
    cache_control: str | None = None,
    min_tier: str | None = None,
    region: str | None = None,
    extra_headers: dict[str, str] | None = None,
) -> dict[str, str]:
    headers: dict[str, str] = {"Content-Type": "application/json"}
    if api_key:
        headers["Authorization"] = f"Bearer {api_key}"
    if session_id:
        headers["X-Loom-Session-Id"] = session_id
    if request_id:
        headers["X-Request-Id"] = request_id
    if cache_bypass:
        headers["X-Loom-Cache-Bypass"] = "true"
    if cache_control:
        headers["Cache-Control"] = cache_control
    if min_tier:
        headers["X-Loom-Min-Tier"] = min_tier
    if region:
        headers["X-Loom-Region"] = region
    if extra_headers:
        headers.update(extra_headers)
    return headers


def _raise_for_loom_error(resp: httpx.Response) -> None:
    if resp.is_success:
        return
    status = resp.status_code
    req_id = resp.headers.get("x-request-id")
    err_code: str | None = None
    err_type: str | None = None
    message = f"Loom gateway returned HTTP {status}"
    try:
        payload = resp.json()
        if isinstance(payload, dict):
            err_obj = payload.get("error")
            if isinstance(err_obj, dict):
                message = str(err_obj.get("message") or message)
                err_code = err_obj.get("code")
                err_type = err_obj.get("type")
            elif isinstance(payload.get("detail"), str):
                message = payload["detail"]
    except (ValueError, TypeError):
        text = resp.text.strip()
        if text:
            message = f"{message}: {text[:240]}"

    kwargs = {"status_code": status, "error_code": err_code, "request_id": req_id}
    if status in (401, 403):
        raise LoomAuthError(message, **kwargs)
    if status == 400 and (err_code == "policy_violation" or err_type == "policy_violation"):
        raise LoomPolicyViolationError(message, **kwargs)
    if status == 402 or err_code == "budget_exceeded":
        raise LoomBudgetExceededError(message, **kwargs)
    if status == 429:
        retry_after_raw = resp.headers.get("retry-after")
        retry_after = None
        if retry_after_raw:
            try:
                retry_after = float(retry_after_raw)
            except ValueError:
                retry_after = None
        raise LoomRateLimitError(message, retry_after=retry_after, **kwargs)
    if status == 499 or err_code == "request_cancelled":
        raise LoomRequestCancelledError(message, **kwargs)
    if status in (502, 503, 504):
        raise LoomUpstreamError(message, **kwargs)
    raise LoomError(message, **kwargs)


def _parse_completion_json(data: dict[str, Any], headers: httpx.Headers) -> LoomResponse:
    choices = data.get("choices") or []
    content = ""
    tool_calls: list[dict[str, Any]] = []
    finish_reason: str | None = None
    if choices and isinstance(choices[0], dict):
        c0 = choices[0]
        finish_reason = c0.get("finish_reason")
        msg = c0.get("message") or {}
        if msg.get("content") is not None:
            content = str(msg.get("content"))
        raw_tc = msg.get("tool_calls")
        if isinstance(raw_tc, list):
            tool_calls = [tc for tc in raw_tc if isinstance(tc, dict)]
    return LoomResponse(
        content=content,
        model=str(data.get("model", "auto")),
        usage=dict(data.get("usage") or {}),
        tool_calls=tool_calls,
        finish_reason=finish_reason,
        raw=data,
        loom=LoomMetadata.from_headers(headers),
    )


def _parse_sse_line(line: str, metadata: LoomMetadata) -> LoomStreamChunk | None:
    stripped = line.strip()
    if not stripped or stripped.startswith(":"):
        return None
    if not stripped.startswith("data:"):
        return None
    payload = stripped[5:].strip()
    if not payload or payload == "[DONE]":
        return None
    try:
        obj = json.loads(payload)
    except ValueError:
        return None
    if not isinstance(obj, dict):
        return None
    if "error" in obj and isinstance(obj["error"], dict):
        msg = str(obj["error"].get("message", "Upstream stream error"))
        raise LoomUpstreamError(msg, status_code=502, error_code=obj["error"].get("code"))

    usage = obj.get("usage") if isinstance(obj.get("usage"), dict) else None
    choices = obj.get("choices") or []
    if not choices:
        if usage is not None:
            return LoomStreamChunk(delta="", usage=usage, loom=metadata)
        return None
    c0 = choices[0] if isinstance(choices[0], dict) else {}
    delta_obj = c0.get("delta") if isinstance(c0.get("delta"), dict) else {}
    delta_text = delta_obj.get("content") or ""
    raw_tc = delta_obj.get("tool_calls")
    tool_calls = [tc for tc in raw_tc if isinstance(tc, dict)] if isinstance(raw_tc, list) else []
    finish = c0.get("finish_reason")
    return LoomStreamChunk(
        delta=str(delta_text),
        tool_calls=tool_calls,
        finish_reason=finish,
        usage=usage,
        loom=metadata if (finish is not None or usage is not None) else None,
    )


def _backoff_seconds(attempt: int, base: float = 0.15) -> float:
    jitter = random.uniform(0.5, 1.0)
    return min(4.0, base * (2**attempt) * jitter)


def openai_client_kwargs(
    base_url: str = "http://127.0.0.1:8080",
    *,
    api_key: str | None = None,
    session_id: str | None = None,
    min_tier: str | None = None,
    region: str | None = None,
    extra_headers: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Return kwargs for drop-in `openai.OpenAI(**openai_client_kwargs(...))` interoperability."""
    resolved_key = _resolve_api_key(api_key) or "loom-local-dev"
    default_headers: dict[str, str] = {}
    if session_id:
        default_headers["X-Loom-Session-Id"] = session_id
    if min_tier:
        default_headers["X-Loom-Min-Tier"] = min_tier
    if region:
        default_headers["X-Loom-Region"] = region
    if extra_headers:
        default_headers.update(extra_headers)
    return {
        "base_url": f"{base_url.rstrip('/')}/v1",
        "api_key": resolved_key,
        "default_headers": default_headers,
    }


def create_openai_client(
    base_url: str = "http://127.0.0.1:8080",
    *,
    async_client: bool = False,
    api_key: str | None = None,
    session_id: str | None = None,
    min_tier: str | None = None,
    region: str | None = None,
    extra_headers: dict[str, str] | None = None,
) -> Any:
    """Create an `openai.OpenAI` or `openai.AsyncOpenAI` client pointed at Loom."""
    try:
        import openai
    except ImportError as exc:
        raise ImportError(
            "Install `openai` (`pip install openai`) to use create_openai_client(), "
            "or use `LoomClient` directly with zero extra dependencies."
        ) from exc
    kwargs = openai_client_kwargs(
        base_url,
        api_key=api_key,
        session_id=session_id,
        min_tier=min_tier,
        region=region,
        extra_headers=extra_headers,
    )
    return openai.AsyncOpenAI(**kwargs) if async_client else openai.OpenAI(**kwargs)


class LoomClient:
    """Synchronous typed client for Loom."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8080",
        *,
        api_key: str | None = None,
        timeout: float = 30.0,
        max_retries: int = 2,
        transport: httpx.BaseTransport | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_key = _resolve_api_key(api_key)
        self.max_retries = max(0, max_retries)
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

    def list_models(self) -> dict[str, Any]:
        resp = self._client.get(
            "/v1/models",
            headers=_build_headers(api_key=self.api_key),
        )
        _raise_for_loom_error(resp)
        return dict(resp.json())

    def explain_route(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        **extra_body: Any,
    ) -> dict[str, Any]:
        """Dry-run routing decision & multi-tier cost comparison (`POST /admin/decide/explain`)."""
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        resp = self._client.post(
            "/admin/decide/explain",
            json=body,
            headers=_build_headers(api_key=self.api_key),
        )
        _raise_for_loom_error(resp)
        return dict(resp.json())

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
        cache_control: str | None = None,
        min_tier: str | None = None,
        region: str | None = None,
        extra_headers: dict[str, str] | None = None,
        **extra_body: Any,
    ) -> LoomResponse:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": False,
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature
        headers = _build_headers(
            api_key=self.api_key,
            session_id=session_id,
            request_id=request_id,
            cache_bypass=cache_bypass,
            cache_control=cache_control,
            min_tier=min_tier,
            region=region,
            extra_headers=extra_headers,
        )

        last_exc: Exception | None = None
        for attempt in range(self.max_retries + 1):
            try:
                resp = self._client.post("/v1/chat/completions", json=body, headers=headers)
            except (httpx.ConnectError, httpx.ReadTimeout, httpx.RemoteProtocolError) as exc:
                last_exc = exc
                if attempt < self.max_retries:
                    time.sleep(_backoff_seconds(attempt))
                    continue
                raise LoomUpstreamError(f"Transport error talking to Loom: {exc}") from exc

            if resp.status_code in (502, 503) and attempt < self.max_retries:
                time.sleep(_backoff_seconds(attempt))
                continue
            _raise_for_loom_error(resp)
            return _parse_completion_json(resp.json(), resp.headers)

        raise LoomUpstreamError(f"Exhausted retries: {last_exc}")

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
        cache_control: str | None = None,
        min_tier: str | None = None,
        region: str | None = None,
        extra_headers: dict[str, str] | None = None,
        **extra_body: Any,
    ) -> Iterator[LoomStreamChunk]:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": True,
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature
        headers = _build_headers(
            api_key=self.api_key,
            session_id=session_id,
            request_id=request_id,
            cache_bypass=cache_bypass,
            cache_control=cache_control,
            min_tier=min_tier,
            region=region,
            extra_headers=extra_headers,
        )

        with self._client.stream("POST", "/v1/chat/completions", json=body, headers=headers) as resp:
            if not resp.is_success:
                resp.read()
                _raise_for_loom_error(resp)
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
        *,
        api_key: str | None = None,
        timeout: float = 30.0,
        max_retries: int = 2,
        transport: httpx.AsyncBaseTransport | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.api_key = _resolve_api_key(api_key)
        self.max_retries = max(0, max_retries)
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

    async def list_models(self) -> dict[str, Any]:
        resp = await self._client.get(
            "/v1/models",
            headers=_build_headers(api_key=self.api_key),
        )
        _raise_for_loom_error(resp)
        return dict(resp.json())

    async def explain_route(
        self,
        prompt_or_messages: str | list[dict[str, Any]],
        *,
        model: str = "auto",
        max_tokens: int | None = None,
        **extra_body: Any,
    ) -> dict[str, Any]:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        resp = await self._client.post(
            "/admin/decide/explain",
            json=body,
            headers=_build_headers(api_key=self.api_key),
        )
        _raise_for_loom_error(resp)
        return dict(resp.json())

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
        cache_control: str | None = None,
        min_tier: str | None = None,
        region: str | None = None,
        extra_headers: dict[str, str] | None = None,
        **extra_body: Any,
    ) -> LoomResponse:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": False,
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature
        headers = _build_headers(
            api_key=self.api_key,
            session_id=session_id,
            request_id=request_id,
            cache_bypass=cache_bypass,
            cache_control=cache_control,
            min_tier=min_tier,
            region=region,
            extra_headers=extra_headers,
        )

        last_exc: Exception | None = None
        for attempt in range(self.max_retries + 1):
            try:
                resp = await self._client.post("/v1/chat/completions", json=body, headers=headers)
            except (httpx.ConnectError, httpx.ReadTimeout, httpx.RemoteProtocolError) as exc:
                last_exc = exc
                if attempt < self.max_retries:
                    await asyncio.sleep(_backoff_seconds(attempt))
                    continue
                raise LoomUpstreamError(f"Transport error talking to Loom: {exc}") from exc

            if resp.status_code in (502, 503) and attempt < self.max_retries:
                await asyncio.sleep(_backoff_seconds(attempt))
                continue
            _raise_for_loom_error(resp)
            return _parse_completion_json(resp.json(), resp.headers)

        raise LoomUpstreamError(f"Exhausted retries: {last_exc}")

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
        cache_control: str | None = None,
        min_tier: str | None = None,
        region: str | None = None,
        extra_headers: dict[str, str] | None = None,
        **extra_body: Any,
    ) -> AsyncIterator[LoomStreamChunk]:
        body: dict[str, Any] = {
            "model": model,
            "messages": _normalize_messages(prompt_or_messages),
            "stream": True,
            **extra_body,
        }
        if max_tokens is not None:
            body["max_tokens"] = max_tokens
        if temperature is not None:
            body["temperature"] = temperature
        headers = _build_headers(
            api_key=self.api_key,
            session_id=session_id,
            request_id=request_id,
            cache_bypass=cache_bypass,
            cache_control=cache_control,
            min_tier=min_tier,
            region=region,
            extra_headers=extra_headers,
        )

        async with self._client.stream(
            "POST", "/v1/chat/completions", json=body, headers=headers
        ) as resp:
            if not resp.is_success:
                await resp.aread()
                _raise_for_loom_error(resp)
            metadata = LoomMetadata.from_headers(resp.headers)
            async for line in resp.aiter_lines():
                chunk = _parse_sse_line(line, metadata)
                if chunk is not None:
                    yield chunk
