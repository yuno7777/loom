"""Unit & empirical invariant tests for Milestone 8 (`LOOM-CACHE-008`, `LOOM-RES-001`..`LOOM-RES-005`)."""

from __future__ import annotations

from loom_brain.semantic_cache import GuardrailedSemanticCache, check_semantic_cache_guardrails
from loom_eval.research.aci_conformal import run_aci_shift_experiment
from loom_eval.research.contextual_bandit import run_contextual_bandit_experiment
from loom_eval.research.distill_student import train_distilled_student
from loom_eval.research.lagrangian_router import run_lagrangian_ablation_experiment
from loom_eval.research.run_all import run_semantic_cache_guardrail_eval
from loom_eval.research.speculative_cascade import run_speculative_cascade_experiment


def test_cache008_guardrailed_semantic_cache_blocks_dangerous_queries_and_isolates_tenants() -> None:
    # Disabled by default
    default_cache = GuardrailedSemanticCache()
    assert default_cache.put("Explain photosynthesis in plants.", {"ok": True}, tenant_id="t1") is False

    # Guardrails MUST block numbers, code, temporal/personal context, stochastic temp, tools
    assert check_semantic_cache_guardrails("What is 12 + 34?").eligible is False
    assert check_semantic_cache_guardrails("def foo(x): return x + 1").eligible is False
    assert check_semantic_cache_guardrails("What is the weather today in my city?").eligible is False
    assert check_semantic_cache_guardrails("Explain photosynthesis in plants.", temperature=0.7).eligible is False
    assert check_semantic_cache_guardrails("Explain photosynthesis in plants.", has_tools=True).eligible is False

    # Tenant isolation + paraphrase hit
    cache = GuardrailedSemanticCache(enabled=True, similarity_threshold=0.80)
    assert cache.put("Explain how photosynthesis converts sunlight into energy in plants.", {"ans": "p"}, tenant_id="t-a")
    hit_a, score_a, reason_a = cache.lookup(
        "Explain how photosynthesis converts sunlight into energy in green plants.",
        tenant_id="t-a",
    )
    assert hit_a == {"ans": "p"}
    assert score_a >= 0.80
    assert reason_a is None

    # Different tenant MUST NOT see t-a's cached semantic entry
    hit_b, _, _ = cache.lookup(
        "Explain how photosynthesis converts sunlight into energy in green plants.",
        tenant_id="t-b",
    )
    assert hit_b is None

    eval_res = run_semantic_cache_guardrail_eval()
    assert eval_res["adversarial_false_hit_rate"] == 0.0
    assert eval_res["paraphrase_hit_rate"] >= 0.66


def test_res001_aci_reduces_post_shift_under_routing_significantly() -> None:
    res = run_aci_shift_experiment(alpha_target=0.05, gamma=0.05)
    assert res["aci_post_shift_under_routing_rate"] < res["static_post_shift_under_routing_rate"]
    assert res["aci_post_shift_under_routing_rate"] <= 0.12


def test_res002_linucb_bandit_reduces_regret_and_beats_always_frontier() -> None:
    res = run_contextual_bandit_experiment(rounds=450)
    assert res["late_mean_regret"] < res["early_mean_regret"]
    assert res["bandit_mean_reward"] > res["always_frontier_mean_reward"]


def test_res003_speculative_cascade_produces_valid_frontier() -> None:
    res = run_speculative_cascade_experiment()
    assert res["upfront_fast_first"]["mean_quality"] >= 0.85
    assert len(res["speculative_automix_sweep"]) == 3
    for row in res["speculative_automix_sweep"]:
        assert 0.0 <= row["escalation_rate"] <= 1.0
        assert row["mean_quality"] >= 0.70


def test_res004_lagrangian_kv_beats_no_kv_on_kv_affinity_and_cuts_slo_violations() -> None:
    res = run_lagrangian_ablation_experiment()
    by_name = {a["policy"]: a for a in res["ablations"]}
    frontier = by_name["Always Frontier (Quality-Only)"]
    lag_kv = by_name["Lagrangian Joint (Quality+Cost+SLO+KV)"]
    assert lag_kv["mean_cost_usd"] < frontier["mean_cost_usd"] * 0.5
    assert lag_kv["slo_violation_rate"] < frontier["slo_violation_rate"]
    assert lag_kv["kv_affinity_hit_rate"] > 0.0


def test_res005_distilled_int8_student_is_tiny_fast_and_high_fidelity() -> None:
    student, rep = train_distilled_student()
    assert student.size_bytes() < 64_000  # <64 KB INT8 student!
    assert rep["fp32_int8_agreement"] >= 0.95
    assert rep["cpu_p95_latency_ms"] < 5.0
    assert rep["ood_int8_accuracy"] >= 0.70
