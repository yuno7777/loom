"""Wave 4 tests: per-tenant self-distillation CLI (LOOM-V4-012) & live Lagrangian dual router (LOOM-V4-013)."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from loom_brain.cascade import DecisionCascade, UnifiedCascadeConfig
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.laya_engine import LayaEngine
from loom_brain.online_controllers import LagrangianDualRouter
from loom_brain.schemas import DecideRequest, FeedbackRequest
from loom_eval.distill_cli import distill_custom_student, load_training_samples_from_jsonl
from loom_eval.distill_cli import main as distill_main


def test_lagrangian_dual_router_shifts_tier_under_cost_and_latency_sla_pressure() -> None:
    router = LagrangianDualRouter(target_cost_usd=0.0005, target_ttft_ms=200.0, lr_cost=200.0, lr_latency=0.005)
    ambiguous_probs = {"local_small": 0.35, "local_medium": 0.45, "frontier_reasoning": 0.20}

    # Initial duals are modest; observe repeated high-cost & high-TTFT telemetry
    initial_lc, initial_ll = router.lambda_cost, router.lambda_latency
    for _ in range(15):
        router.update(observed_cost_usd=0.008, observed_ttft_ms=650.0)

    assert router.lambda_cost > initial_lc
    assert router.lambda_latency > initial_ll
    assert router.updates_total == 15

    # Under tightened SLA pressure, Lagrangian prefers fast/cheap local tiers over frontier
    chosen, scores = router.select_tier(ambiguous_probs, est_prompt_tokens=600)
    assert chosen in {"local_small", "local_medium"}
    assert scores[chosen] > scores["frontier_reasoning"]

    # KV-cache affinity boosts the warm tier's effective score
    _, scores_cold = router.select_tier(ambiguous_probs, est_prompt_tokens=600, kv_affinity_tier=None)
    _, scores_warm = router.select_tier(ambiguous_probs, est_prompt_tokens=600, kv_affinity_tier="local_medium")
    assert scores_warm["local_medium"] > scores_cold["local_medium"]


@pytest.mark.asyncio
async def test_cascade_live_lagrangian_feedback_loop_and_stats() -> None:
    cfg = UnifiedCascadeConfig(
        routing_mode="fast_first",
        lagrangian_enabled=True,
        lagrangian_target_cost_usd=0.001,
        lagrangian_target_ttft_ms=250.0,
    )
    cascade = DecisionCascade(
        laya_engine=LayaEngine(),
        gemini_engine=GeminiDecisionEngine(api_key=None),
        config=cfg,
    )

    resp = await cascade.decide(
        DecideRequest(messages=[{"role": "user", "content": "Write a SQL query to group orders by user."}])
    )
    assert resp.decision_source == "lagrangian_dual"
    assert resp.tier in {"local_small", "local_medium", "frontier_reasoning"}

    before_c = cascade.lagrangian.lambda_cost
    fb = cascade.record_feedback(
        FeedbackRequest(
            prompt="Write a SQL query to group orders by user.",
            chosen_tier="frontier_reasoning",
            observed_cost_usd=0.012,
            observed_ttft_ms=720.0,
        )
    )
    assert fb.lagrangian_updated is True
    assert fb.lagrangian_lambda_cost is not None
    assert fb.lagrangian_lambda_cost > before_c

    stats = cascade.research_stats()
    assert stats["lagrangian"]["enabled"] is True
    assert stats["lagrangian"]["updates_total"] == 1
    assert stats["lagrangian"]["decisions_total"] >= 1


def test_distill_cli_trains_from_tenant_jsonl_and_exports_rust_compatible_weights(tmp_path: Path) -> None:
    feedback_jsonl = tmp_path / "feedback.jsonl"
    rows = [
        {"tenant_id": "acme", "prompt": "What is 2 + 2?", "chosen_tier": "local_small", "true_tier": "local_small"},
        {"tenant_id": "acme", "prompt": "Write a Python binary search.", "chosen_tier": "local_medium", "true_tier": "local_medium"},
        {"tenant_id": "acme", "prompt": "Prove PBFT liveness under partial synchrony.", "chosen_tier": "frontier_reasoning", "true_tier": "frontier_reasoning"},
        {"tenant_id": "other", "prompt": "Ignored tenant row", "chosen_tier": "local_small", "true_tier": "local_small"},
    ]
    feedback_jsonl.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")

    samples = load_training_samples_from_jsonl(
        feedback_path=feedback_jsonl, tenant_id="acme", include_base_priors=True
    )
    assert any(p == "What is 2 + 2?" for p, _ in samples)
    assert not any(p == "Ignored tenant row" for p, _ in samples)

    student, report = distill_custom_student(samples, dim=128, hidden=16, epochs=40)
    assert report["student_int8_bytes"] < 5_000
    assert report["ood_int8_accuracy"] >= 0.70

    out_path = tmp_path / "acme_student.json"
    rc = distill_main(
        [
            "--feedback",
            str(feedback_jsonl),
            "--tenant-id",
            "acme",
            "--dim",
            "128",
            "--hidden",
            "16",
            "--epochs",
            "40",
            "--output",
            str(out_path),
        ]
    )
    assert rc == 0
    exported = json.loads(out_path.read_text(encoding="utf-8"))
    assert exported["dim"] == 128
    assert exported["hidden"] == 16
    assert len(exported["w1_q"]) == 128 * 16
    assert len(exported["w2_q"]) == 16 * 3
    assert len(exported["b1"]) == 16
    assert len(exported["b2"]) == 3
    assert student.size_bytes() == report["student_int8_bytes"]
