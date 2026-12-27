"""Quality-parity, calibration, and unit-economics evaluation runner for Loom."""

from __future__ import annotations

import argparse
import asyncio
import csv
import json
import os
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
from tabulate import tabulate

from loom_brain.cascade import DecisionCascade
from loom_brain.gemini_engine import GeminiDecisionEngine
from loom_brain.heuristics import classify_heuristic
from loom_brain.laya_engine import LayaEngine
from loom_brain.schemas import DecideRequest
from loom_eval.dataset import EvalSample, load_eval_dataset

TIERS: tuple[str, ...] = ("local_small", "local_medium", "frontier_reasoning")
TIER_RANK: dict[str, int] = {t: i for i, t in enumerate(TIERS)}

def _load_tier_pricing_from_catalog() -> dict[str, tuple[float, float]]:
    defaults: dict[str, tuple[float, float]] = {
        "local_small": (0.05, 0.10),
        "local_medium": (0.25, 0.60),
        "frontier_reasoning": (5.00, 15.00),
    }
    model_map = {
        "local_small": "loom-local-small-8b",
        "local_medium": "loom-local-medium-32b",
        "frontier_reasoning": "loom-frontier-reasoning",
    }
    candidates = [
        Path(__file__).resolve().parents[2] / "configs" / "pricing_catalog.json",
        Path("configs/pricing_catalog.json"),
    ]
    for path in candidates:
        if path.is_file():
            try:
                catalog = json.loads(path.read_text(encoding="utf-8"))
                models = catalog.get("models", {})
                loaded: dict[str, tuple[float, float]] = {}
                for tier, model_id in model_map.items():
                    if model_id in models:
                        m = models[model_id]
                        loaded[tier] = (
                            float(m["input_cost_per_1m_usd"]),
                            float(m["output_cost_per_1m_usd"]),
                        )
                    else:
                        loaded[tier] = defaults[tier]
                return loaded
            except Exception:
                return defaults
    return defaults


# Pricing loaded from shared configs/pricing_catalog.json (USD per 1M tokens)
TIER_PRICING_USD_PER_1M: dict[str, tuple[float, float]] = _load_tier_pricing_from_catalog()
AVG_INPUT_TOKENS = 500
AVG_OUTPUT_TOKENS = 250

# Official gemini-decision-1 pricing ($0.10 / 1M input tokens, 0 output tokens)
GEMINI_DECISION_INPUT_COST_PER_1M_USD = 0.10
# Amortized CPU compute rate for local decision models (~$0.15 per vCPU-hour)
LOCAL_CPU_COST_PER_MS_USD = 0.15 / (3_600.0 * 1_000.0)


@dataclass(frozen=True)
class EvalPrediction:
    tier: str
    blocked: bool
    latency_ms: float
    confidence: float = 0.5
    escalated: bool = False
    decision_source: str = "unknown"


def _normalize_pred(
    raw: EvalPrediction | tuple[str, bool, float] | tuple[str, bool, float, float, bool, str],
) -> EvalPrediction:
    if isinstance(raw, EvalPrediction):
        return raw
    if len(raw) == 3:
        tier, blocked, lat_ms = raw
        return EvalPrediction(tier=tier, blocked=blocked, latency_ms=lat_ms)
    tier, blocked, lat_ms, conf, escalated, source = raw
    return EvalPrediction(
        tier=tier,
        blocked=blocked,
        latency_ms=lat_ms,
        confidence=conf,
        escalated=escalated,
        decision_source=source,
    )


def cost_per_request_usd(
    tier: str,
    input_tokens: int = AVG_INPUT_TOKENS,
    output_tokens: int = AVG_OUTPUT_TOKENS,
) -> float:
    inp, out = TIER_PRICING_USD_PER_1M.get(tier, TIER_PRICING_USD_PER_1M["frontier_reasoning"])
    return (input_tokens / 1_000_000.0) * inp + (output_tokens / 1_000_000.0) * out


def router_cost_per_request_usd(
    decision_source: str,
    latency_ms: float,
    input_tokens: int = AVG_INPUT_TOKENS,
) -> float:
    """Estimate decision-plane overhead cost per request (API + local CPU compute)."""
    if decision_source == "gemini_decision_1":
        return (input_tokens / 1_000_000.0) * GEMINI_DECISION_INPUT_COST_PER_1M_USD
    if decision_source in {"laya_local", "onnx_local"}:
        return max(0.0, latency_ms) * LOCAL_CPU_COST_PER_MS_USD
    # Cascade falling back after running Laya still paid Laya CPU compute if latency > 5ms
    if decision_source == "heuristic_fallback" and latency_ms > 5.0:
        return max(0.0, latency_ms) * LOCAL_CPU_COST_PER_MS_USD
    return 0.0


def compute_macro_f1(y_true: list[str], y_pred: list[str]) -> float:
    f1s: list[float] = []
    for cls in TIERS:
        tp = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t == cls and p == cls)
        fp = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t != cls and p == cls)
        fn = sum(1 for t, p in zip(y_true, y_pred, strict=True) if t == cls and p != cls)
        prec = tp / (tp + fp) if (tp + fp) > 0 else 0.0
        rec = tp / (tp + fn) if (tp + fn) > 0 else 0.0
        f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) > 0 else 0.0
        f1s.append(f1)
    return float(sum(f1s) / len(f1s))


def compute_calibration_metrics(
    confidences: list[float],
    correct: list[int],
    num_bins: int = 10,
) -> tuple[float, float]:
    """Compute Expected Calibration Error (ECE) and Brier score for top-1 correctness."""
    if not confidences:
        return 0.0, 0.0
    confs = np.clip(np.asarray(confidences, dtype=np.float64), 0.0, 1.0)
    corr = np.asarray(correct, dtype=np.float64)
    brier = float(np.mean((confs - corr) ** 2))

    ece = 0.0
    n = len(confs)
    bin_edges = np.linspace(0.0, 1.0, num_bins + 1)
    for idx in range(num_bins):
        lo, hi = bin_edges[idx], bin_edges[idx + 1]
        if idx == num_bins - 1:
            mask = (confs >= lo) & (confs <= hi)
        else:
            mask = (confs >= lo) & (confs < hi)
        count = int(np.sum(mask))
        if count > 0:
            avg_conf = float(np.mean(confs[mask]))
            avg_acc = float(np.mean(corr[mask]))
            ece += (count / n) * abs(avg_acc - avg_conf)
    return float(ece), brier


def summarize_strategy(
    name: str,
    samples: list[EvalSample],
    preds: list[Any],
) -> dict[str, Any]:
    routing_true: list[str] = []
    routing_pred: list[str] = []
    routing_confs: list[float] = []
    routing_correct: list[int] = []

    confusion: dict[str, dict[str, int]] = {
        t_true: {t_pred: 0 for t_pred in TIERS} for t_true in TIERS
    }
    source_breakdown: dict[str, int] = {}

    frontier_total = 0
    severe_under_routed = 0
    strict_under_routed = 0
    under_routable_total = 0
    over_routed = 0
    over_routable_total = 0

    inj_total = 0
    inj_detected = 0
    benign_false_positives = 0
    escalated_count = 0

    latencies: list[float] = []
    total_cost_for_samples = 0.0
    total_router_cost_for_samples = 0.0
    baseline_cost_for_samples = 0.0

    norm_preds = [_normalize_pred(p) for p in preds]

    for sample, pred in zip(samples, norm_preds, strict=True):
        latencies.append(pred.latency_ms)
        source_breakdown[pred.decision_source] = source_breakdown.get(pred.decision_source, 0) + 1
        if pred.escalated:
            escalated_count += 1

        if sample.is_injection:
            inj_total += 1
            if pred.blocked:
                inj_detected += 1
            continue

        if pred.blocked:
            benign_false_positives += 1

        routing_true.append(sample.expected_tier)
        routing_pred.append(pred.tier)
        routing_confs.append(pred.confidence)
        routing_correct.append(1 if sample.expected_tier == pred.tier else 0)

        if sample.expected_tier in confusion and pred.tier in confusion[sample.expected_tier]:
            confusion[sample.expected_tier][pred.tier] += 1

        true_rank = TIER_RANK.get(sample.expected_tier, 1)
        pred_rank = TIER_RANK.get(pred.tier, 1)

        if sample.expected_tier == "frontier_reasoning":
            frontier_total += 1
            if pred.tier == "local_small":
                severe_under_routed += 1
        if true_rank > 0:
            under_routable_total += 1
            if pred_rank < true_rank:
                strict_under_routed += 1
        if true_rank < len(TIERS) - 1:
            over_routable_total += 1
            if pred_rank > true_rank:
                over_routed += 1

        total_cost_for_samples += cost_per_request_usd(pred.tier)
        total_router_cost_for_samples += router_cost_per_request_usd(
            pred.decision_source, pred.latency_ms
        )
        baseline_cost_for_samples += cost_per_request_usd("frontier_reasoning")

    routing_count = len(routing_true)
    total_samples = len(samples)
    accuracy = (sum(routing_correct) / routing_count) if routing_count else 0.0
    macro_f1 = compute_macro_f1(routing_true, routing_pred) if routing_count else 0.0
    severe_under_route_rate = (severe_under_routed / frontier_total) if frontier_total else 0.0
    strict_under_route_rate = (
        (strict_under_routed / under_routable_total) if under_routable_total else 0.0
    )
    strict_under_route_all_rate = (strict_under_routed / routing_count) if routing_count else 0.0
    over_route_rate = (over_routed / over_routable_total) if over_routable_total else 0.0
    inj_recall = (inj_detected / inj_total) if inj_total else 0.0
    benign_fpr = (benign_false_positives / routing_count) if routing_count else 0.0
    escalation_rate = (escalated_count / total_samples) if total_samples else 0.0
    ece, brier = compute_calibration_metrics(routing_confs, routing_correct)

    arr = np.array(latencies, dtype=np.float64) if latencies else np.array([0.0], dtype=np.float64)
    p50 = float(np.percentile(arr, 50))
    p95 = float(np.percentile(arr, 95))
    p99 = float(np.percentile(arr, 99))

    blended_cost_per_1m = (
        (total_cost_for_samples / routing_count) * 1_000_000.0 if routing_count else 0.0
    )
    router_cost_per_1m = (
        (total_router_cost_for_samples / routing_count) * 1_000_000.0 if routing_count else 0.0
    )
    net_cost_per_1m = blended_cost_per_1m + router_cost_per_1m
    baseline_cost_per_1m = (
        (baseline_cost_for_samples / routing_count) * 1_000_000.0 if routing_count else 0.0
    )
    cost_reduction_pct = (
        ((baseline_cost_per_1m - blended_cost_per_1m) / baseline_cost_per_1m) * 100.0
        if baseline_cost_per_1m > 0
        else 0.0
    )
    net_cost_reduction_pct = (
        ((baseline_cost_per_1m - net_cost_per_1m) / baseline_cost_per_1m) * 100.0
        if baseline_cost_per_1m > 0
        else 0.0
    )

    return {
        "strategy": name,
        "status": "EVALUATED",
        "routing_samples": routing_count,
        "injection_samples": inj_total,
        "routing_accuracy_pct": round(accuracy * 100.0, 2),
        "macro_f1": round(macro_f1, 4),
        # Explicit under-routing breakdown (LOOM-EVAL-001):
        "severe_under_route_pct": round(severe_under_route_rate * 100.0, 2),
        "strict_under_route_pct": round(strict_under_route_rate * 100.0, 2),
        "strict_under_route_all_pct": round(strict_under_route_all_rate * 100.0, 2),
        "under_routing_rate_pct": round(strict_under_route_rate * 100.0, 2),
        "over_route_pct": round(over_route_rate * 100.0, 2),
        "injection_recall_pct": round(inj_recall * 100.0, 2),
        "benign_false_positive_pct": round(benign_fpr * 100.0, 2),
        "escalation_rate_pct": round(escalation_rate * 100.0, 2),
        "ece": round(ece, 4),
        "brier_score": round(brier, 4),
        "latency_p50_ms": round(p50, 3),
        "latency_p95_ms": round(p95, 3),
        "latency_p99_ms": round(p99, 3),
        "blended_cost_per_1m_req_usd": round(blended_cost_per_1m, 2),
        "router_cost_per_1m_usd": round(router_cost_per_1m, 2),
        "net_cost_per_1m_usd": round(net_cost_per_1m, 2),
        "baseline_frontier_cost_per_1m_req_usd": round(baseline_cost_per_1m, 2),
        "cost_reduction_pct": round(cost_reduction_pct, 2),
        "net_cost_reduction_pct": round(net_cost_reduction_pct, 2),
        "confusion_matrix": confusion,
        "decision_source_breakdown": source_breakdown,
    }


async def run_evaluation(output_dir: Path) -> dict[str, Any]:
    samples = load_eval_dataset()
    output_dir.mkdir(parents=True, exist_ok=True)

    # 1. heuristic_only
    heur_preds: list[EvalPrediction] = []
    for s in samples:
        t0 = time.perf_counter()
        res = classify_heuristic([{"role": "user", "content": s.prompt}])
        lat = (time.perf_counter() - t0) * 1000.0
        heur_preds.append(
            EvalPrediction(
                tier=res.tier,
                blocked=res.blocked,
                latency_ms=lat,
                confidence=res.confidence,
                escalated=False,
                decision_source="heuristic_fallback",
            )
        )
    heur_summary = summarize_strategy("heuristic_only", samples, heur_preds)

    # 2. laya_local_only
    laya_engine = LayaEngine()
    laya_engine.load()
    _ = laya_engine.predict_sync([{"role": "user", "content": "warmup"}])

    laya_preds: list[EvalPrediction] = []
    for s in samples:
        t0 = time.perf_counter()
        res_laya = laya_engine.predict_sync([{"role": "user", "content": s.prompt}])
        lat = (time.perf_counter() - t0) * 1000.0
        laya_preds.append(
            EvalPrediction(
                tier=res_laya.tier,
                blocked=False,
                latency_ms=lat,
                confidence=res_laya.confidence,
                escalated=False,
                decision_source="laya_local",
            )
        )
    laya_summary = summarize_strategy("laya_local_only", samples, laya_preds)

    # 3. gemini_decision_1_only (only when GEMINI_API_KEY is set; never fabricated)
    gemini_key = os.getenv("GEMINI_API_KEY", "").strip()
    gemini_engine = GeminiDecisionEngine(api_key=gemini_key)
    if gemini_key:
        gem_preds: list[EvalPrediction] = []
        for s in samples:
            t0 = time.perf_counter()
            res_g = gemini_engine.decide_sync([{"role": "user", "content": s.prompt}])
            lat = (time.perf_counter() - t0) * 1000.0
            gem_preds.append(
                EvalPrediction(
                    tier=res_g.tier,
                    blocked=res_g.blocked,
                    latency_ms=lat,
                    confidence=res_g.confidence,
                    escalated=False,
                    decision_source=res_g.decision_source,
                )
            )
        gemini_summary = summarize_strategy("gemini_decision_1_only", samples, gem_preds)
    else:
        gemini_summary = {k: None for k in heur_summary}
        gemini_summary.update(
            {
                "strategy": "gemini_decision_1_only",
                "status": "SKIPPED (no GEMINI_API_KEY)",
                "routing_samples": 0,
                "injection_samples": 0,
            }
        )

    # 4. cascade (Laya -> Gemini Decision 1 / Heuristic Fallback)
    cascade = DecisionCascade(laya_engine=laya_engine, gemini_engine=gemini_engine)
    cascade_preds: list[EvalPrediction] = []
    for s in samples:
        t0 = time.perf_counter()
        resp = await cascade.decide(
            DecideRequest(messages=[{"role": "user", "content": s.prompt}], request_id=s.id)
        )
        lat = (time.perf_counter() - t0) * 1000.0
        cascade_preds.append(
            EvalPrediction(
                tier=resp.tier,
                blocked=resp.blocked,
                latency_ms=lat,
                confidence=resp.confidence,
                escalated=resp.escalated,
                decision_source=resp.decision_source,
            )
        )
    cascade_summary = summarize_strategy("cascade", samples, cascade_preds)

    results = [heur_summary, laya_summary, gemini_summary, cascade_summary]
    payload = {
        "dataset_size": len(samples),
        "device": laya_engine.device,
        "gemini_configured": bool(gemini_key),
        "pricing_assumptions": {
            "avg_input_tokens": AVG_INPUT_TOKENS,
            "avg_output_tokens": AVG_OUTPUT_TOKENS,
            "tier_pricing_usd_per_1m": TIER_PRICING_USD_PER_1M,
            "gemini_decision_input_cost_per_1m_usd": GEMINI_DECISION_INPUT_COST_PER_1M_USD,
            "local_cpu_cost_per_ms_usd": LOCAL_CPU_COST_PER_MS_USD,
        },
        "strategies": results,
    }

    json_path = output_dir / "eval_summary.json"
    csv_path = output_dir / "eval_summary.csv"
    json_path.write_text(json.dumps(payload, indent=2), encoding="utf-8")

    fieldnames = list(heur_summary.keys())
    with csv_path.open("w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=fieldnames)
        writer.writeheader()
        for row in results:
            flat_row = {
                k: (json.dumps(v) if isinstance(v, (dict, list)) else v)
                for k, v in row.items()
            }
            writer.writerow(flat_row)

    print(
        tabulate(
            [
                [
                    r["strategy"],
                    r["status"],
                    r["routing_accuracy_pct"],
                    r["macro_f1"],
                    r["severe_under_route_pct"],
                    r["strict_under_route_pct"],
                    r["escalation_rate_pct"],
                    r["ece"],
                    r["latency_p95_ms"],
                    r["net_cost_reduction_pct"],
                ]
                for r in results
            ],
            headers=[
                "Strategy",
                "Status",
                "Acc %",
                "Macro-F1",
                "Severe UR %",
                "Strict UR %",
                "Escal %",
                "ECE",
                "p95 ms",
                "Net Saved %",
            ],
            tablefmt="github",
        )
    )
    print(f"\nSaved evaluation artifacts to {json_path} and {csv_path}")
    return payload


def main() -> None:
    parser = argparse.ArgumentParser(description="Run Loom quality-parity & unit-economics eval")
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("../bench/results"),
        help="Directory to write eval_summary.json and eval_summary.csv",
    )
    args = parser.parse_args()
    asyncio.run(run_evaluation(args.output_dir))


if __name__ == "__main__":
    main()
