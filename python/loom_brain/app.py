"""FastAPI control-plane service for Loom (`loom_brain`) with W3C traceparent propagation, OTel GenAI logging, and non-blocking preload."""

from __future__ import annotations

import asyncio
import hmac
import json
import logging
import os
import secrets
import time
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

from fastapi import FastAPI, HTTPException, Request, Response

from loom_brain.cascade import DecisionCascade, UnifiedCascadeConfig, load_unified_cascade_config
from loom_brain.fast_router import FastStage1Router
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest, DecideResponse, FeedbackRequest, FeedbackResponse

logging.basicConfig(
    level=os.getenv("LOOM_LOG_LEVEL", "INFO"),
    format="%(asctime)s %(levelname)s %(name)s: %(message)s",
)
logger = logging.getLogger(__name__)


def _ensure_traceparent(incoming: str | None) -> str:
    if incoming and incoming.startswith("00-") and len(incoming) >= 55:
        return incoming
    trace_id = secrets.token_hex(16)
    span_id = secrets.token_hex(8)
    return f"00-{trace_id}-{span_id}-01"


def _verify_internal_token(request: Request, expected: str | None) -> None:
    if not expected:
        return
    supplied = request.headers.get("x-loom-internal-token", "")
    if not hmac.compare_digest(supplied.encode("utf-8"), expected.encode("utf-8")):
        raise HTTPException(status_code=401, detail="Invalid or missing internal service token")


def create_app(
    laya_engine: LayaEngine | None = None,
    gemini_engine: GeminiDecisionEngine | None = None,
    preload_laya: bool = True,
    routing_mode: str | None = None,
    internal_auth_token: str | None = None,
    config: UnifiedCascadeConfig | None = None,
) -> FastAPI:
    cfg = config or load_unified_cascade_config()
    laya_inst = laya_engine or LayaEngine()
    gemini_inst = gemini_engine or GeminiDecisionEngine(
        injection_threshold=cfg.injection_threshold
    )
    fast_router = FastStage1Router()
    cascade = DecisionCascade(
        laya_engine=laya_inst,
        gemini_engine=gemini_inst,
        fast_router=fast_router,
        routing_mode=routing_mode,
        config=cfg,
    )
    expected_internal_token = (
        internal_auth_token
        if internal_auth_token is not None
        else (os.getenv("LOOM_INTERNAL_AUTH_TOKEN", "").strip() or None)
    )

    preload_task: asyncio.Task[None] | None = None

    @asynccontextmanager
    async def lifespan(_app: FastAPI) -> AsyncIterator[None]:
        nonlocal preload_task
        should_preload = (
            preload_laya
            and not laya_inst.is_loaded
            and (
                cascade.routing_mode == "laya_first"
                or os.getenv("LOOM_PRELOAD_LAYA", "false").lower() in {"1", "true", "yes"}
            )
        )
        if should_preload:
            # Non-blocking background preload so /healthz returns 200 and /readyz returns 503 during warmup (LOOM-ML-003)
            async def _bg_load() -> None:
                try:
                    await asyncio.to_thread(laya_inst.load)
                except Exception as exc:
                    logger.error("Background Laya preload failed: %s", exc)

            preload_task = asyncio.create_task(_bg_load())
        yield
        if preload_task is not None and not preload_task.done():
            preload_task.cancel()

    app = FastAPI(
        title="Loom Brain Control Plane",
        version="0.2.0",
        lifespan=lifespan,
    )
    app.state.laya_engine = laya_inst
    app.state.gemini_engine = gemini_inst
    app.state.fast_router = fast_router
    app.state.cascade = cascade

    @app.middleware("http")
    async def otel_traceparent_middleware(request: Request, call_next: Any) -> Response:
        """Propagates W3C traceparent and emits OpenTelemetry GenAI semantic log attributes (LOOM-INFRA-002)."""
        traceparent = _ensure_traceparent(request.headers.get("traceparent"))
        start = time.perf_counter()
        response: Response = await call_next(request)
        elapsed_ms = (time.perf_counter() - start) * 1000.0
        response.headers["traceparent"] = traceparent
        if os.getenv("LOOM_LOG_FORMAT", "text").strip().lower() == "json":
            logger.info(
                json.dumps(
                    {
                        "service.name": "loom-brain",
                        "traceparent": traceparent,
                        "http.route": request.url.path,
                        "http.status_code": response.status_code,
                        "gen_ai.system": "loom_router",
                        "loom.routing_mode": app.state.cascade.routing_mode,
                        "duration_ms": round(elapsed_ms, 3),
                    }
                )
            )
        return response

    @app.post("/v1/decide", response_model=DecideResponse)
    async def decide(req: DecideRequest, request: Request) -> DecideResponse:
        _verify_internal_token(request, expected_internal_token)
        return await app.state.cascade.decide(req)

    @app.get("/healthz")
    async def healthz() -> dict[str, Any]:
        return {
            "status": "ok",
            "routing_mode": app.state.cascade.routing_mode,
            "laya_loaded": app.state.laya_engine.is_loaded,
            "fast_router_ready": True,
            "gemini_configured": app.state.gemini_engine.is_configured,
            "device": app.state.laya_engine.device,
            "routing_cache": {
                "hits": app.state.cascade.routing_cache.hits,
                "misses": app.state.cascade.routing_cache.misses,
            },
        }

    @app.get("/readyz")
    async def readyz() -> dict[str, Any]:
        if app.state.cascade.routing_mode == "laya_first" and not app.state.laya_engine.is_loaded:
            raise HTTPException(status_code=503, detail="Laya model weights not yet loaded")
        return {
            "status": "ready",
            "routing_mode": app.state.cascade.routing_mode,
            "laya_loaded": app.state.laya_engine.is_loaded,
            "device": app.state.laya_engine.device,
        }

    @app.get("/v1/shadow/stats")
    async def shadow_stats() -> dict[str, Any]:
        return app.state.cascade.shadow_tracker.snapshot()

    @app.post("/v1/feedback", response_model=FeedbackResponse)
    async def record_feedback(req: FeedbackRequest, request: Request) -> FeedbackResponse:
        _verify_internal_token(request, expected_internal_token)
        return app.state.cascade.record_feedback(req)

    @app.get("/v1/research/stats")
    async def research_stats(request: Request) -> dict[str, Any]:
        _verify_internal_token(request, expected_internal_token)
        return app.state.cascade.research_stats()

    return app


app = create_app()
