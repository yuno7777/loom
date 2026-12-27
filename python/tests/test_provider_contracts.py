"""Offline contract tests for all 8 Loom provider families and paid-API safety gate (LOOM-V4-007)."""

from __future__ import annotations

import pytest

from loom_eval.provider_contracts import (
    PROVIDER_CONTRACTS,
    main,
    run_live_smoke,
    verify_all_offline_contracts,
)


def test_all_eight_provider_contracts_verify_offline() -> None:
    report = verify_all_offline_contracts()
    assert report["total_contracts"] == 8
    names = {p["provider"] for p in report["providers"]}
    assert {
        "openai",
        "anthropic",
        "gemini",
        "azure_openai",
        "aws_bedrock",
        "vertex_ai",
        "groq",
        "ollama_vllm",
    } == names
    assert len(PROVIDER_CONTRACTS) == 8


def test_paid_provider_live_smoke_refuses_without_explicit_confirmation() -> None:
    with pytest.raises(PermissionError):
        run_live_smoke(
            provider="anthropic",
            proxy_url="http://127.0.0.1:8080",
            model="claude-3-5-sonnet",
            confirm_paid_api=False,
        )
    assert main(["--live", "--provider", "openai"]) == 2
    assert main([]) == 0
