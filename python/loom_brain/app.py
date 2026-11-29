"""FastAPI control-plane service for Loom (`loom_brain`)."""

from __future__ import annotations

import logging
import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

from fastapi import FastAPI, HTTPException

from loom_brain.cascade import DecisionCascade
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest, DecideResponse

logging.basicConfig(
    level=os.getenv("LOOM_LOG_LEVEL", "INFO"),
    format="%(asctime)s %(levelname)s %(name)s: %(message)s",
)
logger = logging.getLogger(__name__)


def create_app(
    laya_engine: LayaEngine | None = None,
    gemini_engine: GeminiDecisionEngine | None = None,
    preload_laya: bool = True,
) -> FastAPI:
    laya_inst = laya_engine or LayaEngine()
    gemini_inst = gemini_engine or GeminiDecisionEngine()
    cascade = DecisionCascade(laya_engine=laya_inst, gemini_engine=gemini_inst)

    @asynccontextmanager
    async def lifespan(_app: FastAPI) -> AsyncIterator[None]:
        if preload_laya and not laya_inst.is_loaded:
            try:
                laya_inst.load()
            except Exception as exc:
                logger.error("Failed to preload Laya weights at startup: %s", exc)
        yield

    app = FastAPI(
        title="Loom Brain Control Plane",
        version="0.1.0",
        lifespan=lifespan,
    )
    app.state.laya_engine = laya_inst
    app.state.gemini_engine = gemini_inst
    app.state.cascade = cascade

    @app.post("/v1/decide", response_model=DecideResponse)
    async def decide(req: DecideRequest) -> DecideResponse:
        return await app.state.cascade.decide(req)

    @app.get("/healthz")
    async def healthz() -> dict[str, Any]:
        return {
            "status": "ok",
            "laya_loaded": app.state.laya_engine.is_loaded,
            "gemini_configured": app.state.gemini_engine.is_configured,
            "device": app.state.laya_engine.device,
        }

    @app.get("/readyz")
    async def readyz() -> dict[str, Any]:
        if not app.state.laya_engine.is_loaded:
            raise HTTPException(status_code=503, detail="Laya model weights not yet loaded")
        return {"status": "ready", "device": app.state.laya_engine.device}

    return app


app = create_app()
