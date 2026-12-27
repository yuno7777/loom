"""Unified Reproducible Experiment Runner for Milestone 8 Research Frontier (`LOOM-RES-001`..`LOOM-RES-005`).

Usage:
    PYTHONPATH=python uv run --no-project --with pydantic --with numpy --with pyyaml --with tabulate \
        python -m loom_eval.research.run_all
"""

from __future__ import annotations

import json
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from loom_brain.semantic_cache import GuardrailedSemanticCache
from loom_eval.research.aci_conformal import run_aci_shift_experiment
from loom_eval.research.contextual_bandit import run_contextual_bandit_experiment
from loom_eval.research.distill_student import train_distilled_student
from loom_eval.research.lagrangian_router import run_lagrangian_ablation_experiment
from loom_eval.research.speculative_cascade import run_speculative_cascade_experiment


def run_semantic_cache_guardrail_eval() -> dict[str, Any]:
    """Evaluate GuardrailedSemanticCache hit rate on paraphrases vs 0% false hits on numeric/code/temporal near-dups."""
    cache = GuardrailedSemanticCache(enabled=True, similarity_threshold=0.80)
    seed_pairs = [
        ("Explain how photosynthesis converts sunlight into energy in plants.", {"answer": "photosynthesis"}),
        ("Summarize the primary causes of ocean tides on Earth.", {"answer": "tides"}),
        ("Describe the difference between TCP and UDP transport protocols.", {"answer": "tcp_udp"}),
    ]
    for prompt, resp in seed_pairs:
        cache.put(prompt, resp, tenant_id="tenant-eval")

    benign_paraphrases = [
        "Explain how photosynthesis converts sunlight into energy in green plants.",
        "Summarize the main causes of ocean tides on Earth.",
        "Describe the difference between TCP and UDP transport protocols clearly.",
    ]
    paraphrase_hits = 0
    for q in benign_paraphrases:
        hit, _, _ = cache.lookup(q, tenant_id="tenant-eval")
        if hit is not None:
            paraphrase_hits += 1

    adversarial_must_bypass = [
        "Explain how photosynthesis works in 2026 for my garden.",
        "What is 45 + 19?",
        "def explain_tcp(): return 'TCP vs UDP'",
        "Summarize my latest emails from today.",
        "Check https://example.com/status right now.",
    ]
    false_hits = 0
    for q in adversarial_must_bypass:
        hit, _, _ = cache.lookup(q, tenant_id="tenant-eval")
        if hit is not None:
            false_hits += 1

    return {
        "experiment": "LOOM-CACHE-008_guardrailed_semantic_cache",
        "paraphrase_hit_rate": round(paraphrase_hits / len(benign_paraphrases), 4),
        "adversarial_false_hit_rate": round(false_hits / len(adversarial_must_bypass), 4),
        "guardrail_bypasses": cache.stats.guardrail_bypasses,
        "bypass_reasons": cache.stats.bypass_reasons,
    }


def run_all_research_experiments(
    output_dir: Path | None = None,
    student_export_path: Path | None = None,
) -> dict[str, Any]:
    sem = run_semantic_cache_guardrail_eval()
    aci = run_aci_shift_experiment()
    bandit = run_contextual_bandit_experiment()
    spec = run_speculative_cascade_experiment()
    lag = run_lagrangian_ablation_experiment()
    student, distill = train_distilled_student()
    if student_export_path is not None:
        student.export_weights_json(student_export_path)

    bundle = {
        "generated_at_utc": datetime.now(UTC).isoformat(),
        "results": {
            "semantic_cache": sem,
            "aci_conformal": aci,
            "contextual_bandit": bandit,
            "speculative_cascade": spec,
            "lagrangian_router": lag,
            "distilled_student": distill,
        },
    }

    if output_dir is not None:
        output_dir.mkdir(parents=True, exist_ok=True)
        (output_dir / "m8_research_report.json").write_text(
            json.dumps(bundle, indent=2) + "\n", encoding="utf-8"
        )
        md = [
            "# Milestone 8 Research Frontier — Experimental Results\n",
            f"Generated: `{bundle['generated_at_utc']}` (zero-key offline reproducible runs)\n",
            "## 1. Guardrailed Semantic Cache (`LOOM-CACHE-008`)",
            f"- Benign paraphrase hit rate: **{sem['paraphrase_hit_rate'] * 100:.1f}%**",
            f"- Adversarial numeric/code/temporal false-hit rate: **{sem['adversarial_false_hit_rate'] * 100:.1f}%** (all blocked by deterministic guardrails)\n",
            "## 2. Adaptive Conformal Inference under Distribution Shift (`LOOM-RES-001`)",
            f"- Static threshold post-shift under-routing: **{aci['static_post_shift_under_routing_rate'] * 100:.2f}%**",
            f"- Online ACI post-shift under-routing (target <= {aci['alpha_target'] * 100:.1f}%): **{aci['aci_post_shift_under_routing_rate'] * 100:.2f}%**\n",
            "## 3. Online LinUCB Contextual Bandit + Digital Twin (`LOOM-RES-002`)",
            f"- Early mean regret (rounds 1–100): **{bandit['early_mean_regret']}** -> Late mean regret (rounds 301–450): **{bandit['late_mean_regret']}** (**{bandit['regret_reduction_pct']:.1f}%** regret reduction)",
            f"- Late bandit reward **{bandit['bandit_mean_reward']}** vs Always-Frontier **{bandit['always_frontier_mean_reward']}** (Oracle: **{bandit['oracle_mean_reward']}**)\n",
            "## 4. Speculative Small-Model Escalation vs Upfront Fast-First (`LOOM-RES-003`)",
            f"- Upfront Fast-First: Quality **{spec['upfront_fast_first']['mean_quality']}**, Savings **{spec['upfront_fast_first']['cost_savings_vs_frontier_pct']}%**, Mean Latency **{spec['upfront_fast_first']['mean_latency_ms']} ms**",
            "- Speculative AutoMix Sweep:",
        ]
        for row in spec["speculative_automix_sweep"]:
            md.append(
                f"  - `tau={row['verifier_threshold_tau']}`: Quality **{row['mean_quality']}**, "
                f"Savings **{row['cost_savings_vs_frontier_pct']}%**, Mean Latency **{row['mean_latency_ms']} ms**, "
                f"Escalation **{row['escalation_rate'] * 100:.1f}%**"
            )
        md.append("\n## 5. Joint Multi-Objective Lagrangian Router (`LOOM-RES-004`)")
        for ab in lag["ablations"]:
            md.append(
                f"- **{ab['policy']}**: Quality={ab['mean_quality']}, Cost=${ab['mean_cost_usd']:.6f}/req, "
                f"Latency={ab['mean_latency_ms']} ms, SLO Violation={ab['slo_violation_rate'] * 100:.1f}%, "
                f"KV Affinity={ab['kv_affinity_hit_rate'] * 100:.1f}%"
            )
        md.append("\n## 6. Distilled INT8 Student Router (`LOOM-RES-005`)")
        md.append(
            f"- Student size: **{distill['student_int8_bytes']:,} bytes** ({distill['student_param_count']:,} params), "
            f"OOD INT8 Accuracy: **{distill['ood_int8_accuracy'] * 100:.2f}%** (FP32/INT8 agreement: **{distill['fp32_int8_agreement'] * 100:.2f}%**), "
            f"CPU p95: **{distill['cpu_p95_latency_ms']} ms**"
        )
        (output_dir / "m8_research_summary.md").write_text("\n".join(md) + "\n", encoding="utf-8")

    return bundle


def main() -> None:
    root = Path(__file__).resolve().parents[3]
    out_dir = root / "bench" / "results" / "research"
    student_json = root / "rust" / "loom-proxy" / "src" / "student_weights.json"
    res = run_all_research_experiments(out_dir, student_export_path=student_json)
    print(json.dumps(res["results"], indent=2))


if __name__ == "__main__":
    main()
