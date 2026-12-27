"""Unit-Economics Break-Even Analyzer for Loom (`LOOM-COST-004`).

Models the full Total Cost of Ownership (TCO) of running Loom vs calling a frontier LLM directly:
- Upstream token spend (normal input, cached-read input, output, reasoning tokens)
- Decision-plane cost (Fast-First CPU amortization, optional Laya GPU/CPU, Gemini escalation API)
- Infrastructure fixed cost (Rust proxy, Python brain, Redis)
- Retry/failover waste factor
- Cache hit ratio (L1/L2 exact hits + provider prompt-cache hits)

Usage:
    PYTHONPATH=python python -m loom_eval.economics --qps 20 --avg-prompt-tokens 800 --avg-output-tokens 300
"""

from __future__ import annotations

import argparse
import json
from dataclasses import asdict, dataclass


@dataclass(frozen=True)
class EconomicsScenario:
    name: str
    qps: float
    avg_prompt_tokens: int
    avg_output_tokens: int
    cache_hit_rate: float = 0.25
    provider_prompt_cache_hit_rate: float = 0.20
    # Tier shares of cache-miss traffic (must sum to 1.0)
    share_small: float = 0.45
    share_medium: float = 0.35
    share_frontier: float = 0.20
    # Tier pricing (USD per 1M tokens)
    small_in_per_1m: float = 0.05
    small_out_per_1m: float = 0.10
    medium_in_per_1m: float = 0.25
    medium_out_per_1m: float = 0.60
    frontier_in_per_1m: float = 5.00
    frontier_out_per_1m: float = 15.00
    prompt_cache_discount: float = 0.75  # 75% discount on cached prompt reads
    # Decision plane & reliability overhead
    router_mode: str = "fast_first"  # "fast_first" | "laya_cpu" | "gemini_cascade"
    gemini_escalation_rate: float = 0.08
    gemini_decision_usd_per_req: float = 0.00015
    retry_waste_ratio: float = 0.015
    # Fixed monthly infrastructure cost (USD / month for 30 days)
    proxy_monthly_usd: float = 25.0
    brain_monthly_usd: float = 40.0
    redis_monthly_usd: float = 35.0


@dataclass(frozen=True)
class EconomicsReport:
    scenario: str
    monthly_requests: float
    direct_frontier_monthly_usd: float
    loom_upstream_monthly_usd: float
    loom_decision_plane_monthly_usd: float
    loom_retry_waste_monthly_usd: float
    loom_infra_monthly_usd: float
    loom_total_monthly_usd: float
    net_monthly_savings_usd: float
    net_savings_pct: float
    break_even_qps: float | None
    saves_money: bool
    verdict: str


SECONDS_PER_MONTH = 30.0 * 24.0 * 3600.0


def _tier_req_cost(
    prompt_tokens: int,
    output_tokens: int,
    in_rate: float,
    out_rate: float,
    prompt_cache_hit_rate: float,
    prompt_cache_discount: float,
) -> float:
    effective_in_rate = in_rate * (1.0 - prompt_cache_hit_rate * prompt_cache_discount)
    return (prompt_tokens / 1_000_000.0) * effective_in_rate + (
        output_tokens / 1_000_000.0
    ) * out_rate


def evaluate_economics(s: EconomicsScenario) -> EconomicsReport:
    monthly_reqs = s.qps * SECONDS_PER_MONTH

    # Direct frontier baseline (no gateway cache, direct provider prompt caching optional at half rate)
    direct_req_cost = _tier_req_cost(
        s.avg_prompt_tokens,
        s.avg_output_tokens,
        s.frontier_in_per_1m,
        s.frontier_out_per_1m,
        0.0,
        0.0,
    )
    direct_monthly = monthly_reqs * direct_req_cost

    # Loom cache-miss blended upstream cost
    miss_rate = max(0.0, min(1.0, 1.0 - s.cache_hit_rate))
    small_cost = _tier_req_cost(
        s.avg_prompt_tokens,
        s.avg_output_tokens,
        s.small_in_per_1m,
        s.small_out_per_1m,
        s.provider_prompt_cache_hit_rate,
        s.prompt_cache_discount,
    )
    med_cost = _tier_req_cost(
        s.avg_prompt_tokens,
        s.avg_output_tokens,
        s.medium_in_per_1m,
        s.medium_out_per_1m,
        s.provider_prompt_cache_hit_rate,
        s.prompt_cache_discount,
    )
    front_cost = _tier_req_cost(
        s.avg_prompt_tokens,
        s.avg_output_tokens,
        s.frontier_in_per_1m,
        s.frontier_out_per_1m,
        s.provider_prompt_cache_hit_rate,
        s.prompt_cache_discount,
    )
    blended_miss_cost = (
        s.share_small * small_cost + s.share_medium * med_cost + s.share_frontier * front_cost
    )
    loom_upstream_per_req = miss_rate * blended_miss_cost

    # Decision plane marginal cost per cache-miss request
    if s.router_mode == "fast_first":
        decision_per_miss = (
            0.000001 + s.gemini_escalation_rate * s.gemini_decision_usd_per_req
        )
    elif s.router_mode == "laya_cpu":
        # ~500 ms CPU inference at ~$0.04/vCPU-hr ≈ $0.0000055/req + escalation
        decision_per_miss = (
            0.000006 + s.gemini_escalation_rate * s.gemini_decision_usd_per_req
        )
    else:
        # Always invoking external Gemini decision API on cache misses
        decision_per_miss = s.gemini_decision_usd_per_req

    decision_per_req = miss_rate * decision_per_miss
    retry_per_req = loom_upstream_per_req * s.retry_waste_ratio

    variable_cost_per_req = loom_upstream_per_req + decision_per_req + retry_per_req
    margin_per_req = direct_req_cost - variable_cost_per_req

    infra_monthly = s.proxy_monthly_usd + s.brain_monthly_usd + s.redis_monthly_usd
    if s.router_mode == "laya_cpu":
        # Laya 421M requires heavier CPU/RAM pods for comparable QPS
        infra_monthly += 120.0

    loom_upstream_monthly = monthly_reqs * loom_upstream_per_req
    loom_decision_monthly = monthly_reqs * decision_per_req
    loom_retry_monthly = monthly_reqs * retry_per_req
    loom_total_monthly = (
        loom_upstream_monthly + loom_decision_monthly + loom_retry_monthly + infra_monthly
    )

    net_savings = direct_monthly - loom_total_monthly
    net_savings_pct = (net_savings / direct_monthly * 100.0) if direct_monthly > 0 else 0.0

    break_even_qps: float | None = None
    if margin_per_req > 0:
        break_even_qps = round(infra_monthly / (margin_per_req * SECONDS_PER_MONTH), 4)

    saves_money = net_savings > 0.0
    if saves_money:
        verdict = (
            f"PROFITABLE: saves ${net_savings:,.2f}/mo ({net_savings_pct:.1f}%); "
            f"breaks even at {break_even_qps} QPS."
        )
    elif break_even_qps is not None:
        verdict = (
            f"BELOW BREAK-EVEN: loses ${abs(net_savings):,.2f}/mo at {s.qps} QPS "
            f"(needs >= {break_even_qps} QPS to amortize ${infra_monthly:.0f}/mo infra)."
        )
    else:
        verdict = (
            "NEGATIVE UNIT MARGIN: marginal routing/decision overhead exceeds upstream savings "
            "(switch to fast_first or embedded Rust router for short prompts)."
        )

    return EconomicsReport(
        scenario=s.name,
        monthly_requests=round(monthly_reqs, 1),
        direct_frontier_monthly_usd=round(direct_monthly, 2),
        loom_upstream_monthly_usd=round(loom_upstream_monthly, 2),
        loom_decision_plane_monthly_usd=round(loom_decision_monthly, 2),
        loom_retry_waste_monthly_usd=round(loom_retry_monthly, 2),
        loom_infra_monthly_usd=round(infra_monthly, 2),
        loom_total_monthly_usd=round(loom_total_monthly, 2),
        net_monthly_savings_usd=round(net_savings, 2),
        net_savings_pct=round(net_savings_pct, 2),
        break_even_qps=break_even_qps,
        saves_money=saves_money,
        verdict=verdict,
    )


def default_benchmark_matrix() -> list[EconomicsReport]:
    scenarios = [
        EconomicsScenario(
            name="hobby_low_qps_short_prompts",
            qps=0.05,
            avg_prompt_tokens=120,
            avg_output_tokens=60,
            cache_hit_rate=0.10,
            router_mode="fast_first",
        ),
        EconomicsScenario(
            name="startup_saas_10qps_fast_first",
            qps=10.0,
            avg_prompt_tokens=600,
            avg_output_tokens=250,
            cache_hit_rate=0.25,
            router_mode="fast_first",
        ),
        EconomicsScenario(
            name="enterprise_agent_50qps_fast_first",
            qps=50.0,
            avg_prompt_tokens=1800,
            avg_output_tokens=400,
            cache_hit_rate=0.35,
            provider_prompt_cache_hit_rate=0.50,
            router_mode="fast_first",
        ),
        EconomicsScenario(
            name="tiny_prompts_gemini_every_req",
            qps=10.0,
            avg_prompt_tokens=20,
            avg_output_tokens=10,
            cache_hit_rate=0.0,
            share_small=0.10,
            share_medium=0.20,
            share_frontier=0.70,
            router_mode="gemini_cascade",
        ),
    ]
    return [evaluate_economics(sc) for sc in scenarios]


def main() -> None:
    parser = argparse.ArgumentParser(description="Loom Unit-Economics Break-Even Analyzer")
    parser.add_argument("--qps", type=float, default=None, help="Requests per second")
    parser.add_argument("--avg-prompt-tokens", type=int, default=600)
    parser.add_argument("--avg-output-tokens", type=int, default=250)
    parser.add_argument("--cache-hit-rate", type=float, default=0.25)
    parser.add_argument(
        "--router-mode",
        choices=["fast_first", "laya_cpu", "gemini_cascade"],
        default="fast_first",
    )
    parser.add_argument("--json", action="store_true", help="Emit JSON output")
    args = parser.parse_args()

    if args.qps is not None:
        reports = [
            evaluate_economics(
                EconomicsScenario(
                    name="custom",
                    qps=args.qps,
                    avg_prompt_tokens=args.avg_prompt_tokens,
                    avg_output_tokens=args.avg_output_tokens,
                    cache_hit_rate=args.cache_hit_rate,
                    router_mode=args.router_mode,
                )
            )
        ]
    else:
        reports = default_benchmark_matrix()

    if args.json:
        print(json.dumps([asdict(r) for r in reports], indent=2))
        return

    for rep in reports:
        print(f"[{rep.scenario}]")
        print(
            f"  Direct Frontier: ${rep.direct_frontier_monthly_usd:,.2f}/mo | "
            f"Loom Total: ${rep.loom_total_monthly_usd:,.2f}/mo "
            f"(upstream=${rep.loom_upstream_monthly_usd:,.2f}, "
            f"decision=${rep.loom_decision_plane_monthly_usd:,.2f}, "
            f"retry=${rep.loom_retry_waste_monthly_usd:,.2f}, "
            f"infra=${rep.loom_infra_monthly_usd:,.2f})"
        )
        print(f"  Verdict: {rep.verdict}\n")


if __name__ == "__main__":
    main()
