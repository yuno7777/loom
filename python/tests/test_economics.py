"""Unit tests for the Loom Unit-Economics Break-Even Analyzer (`LOOM-COST-004`)."""

from __future__ import annotations

from loom_eval.economics import EconomicsScenario, default_benchmark_matrix, evaluate_economics


def test_economics_distinguishes_profitable_vs_below_breakeven_regimes() -> None:
    low = evaluate_economics(
        EconomicsScenario(
            name="tiny_traffic",
            qps=0.01,
            avg_prompt_tokens=100,
            avg_output_tokens=50,
            router_mode="fast_first",
        )
    )
    assert low.saves_money is False
    assert low.break_even_qps is not None
    assert low.break_even_qps > 0.01

    high = evaluate_economics(
        EconomicsScenario(
            name="production_traffic",
            qps=25.0,
            avg_prompt_tokens=800,
            avg_output_tokens=300,
            cache_hit_rate=0.30,
            router_mode="fast_first",
        )
    )
    assert high.saves_money is True
    assert high.net_monthly_savings_usd > 0.0
    assert high.net_savings_pct > 50.0


def test_negative_unit_margin_detected_for_expensive_api_router_on_tiny_prompts() -> None:
    bad = evaluate_economics(
        EconomicsScenario(
            name="overkill_gemini_router",
            qps=10.0,
            avg_prompt_tokens=15,
            avg_output_tokens=5,
            cache_hit_rate=0.0,
            share_small=0.10,
            share_medium=0.20,
            share_frontier=0.70,
            router_mode="gemini_cascade",
        )
    )
    assert bad.saves_money is False
    assert bad.break_even_qps is None


def test_default_matrix_covers_multiple_regimes() -> None:
    reports = default_benchmark_matrix()
    assert len(reports) == 4
    assert any(r.saves_money for r in reports)
    assert any(not r.saves_money for r in reports)
