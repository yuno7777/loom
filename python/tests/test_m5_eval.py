"""Tests for Milestone 5 OOD benchmarks, RouterBench adapter, 95% CIs, Pareto AUQCC, live study dry-run, and CI gate."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from loom_eval.benchmarks import (
    bootstrap_ci,
    load_ood_benchmark,
    load_routerbench_records,
    run_ood_and_pareto_suite,
    write_pareto_reports,
)
from loom_eval.ci_gate import run_ci_gate
from loom_eval.dataset import load_eval_dataset
from loom_eval.live_study import run_live_study


def test_ood_benchmark_has_zero_overlap_with_legacy_dataset() -> None:
    legacy = {s.prompt.strip().lower() for s in load_eval_dataset()}
    ood = load_ood_benchmark()
    assert len(ood) == 150
    overlap = {r.prompt.strip().lower() for r in ood} & legacy
    assert not overlap, f"OOD benchmark overlapped with legacy dataset: {overlap}"


def test_routerbench_adapter_and_bootstrap_ci(tmp_path: Path) -> None:
    rb_file = tmp_path / "mini_rb.jsonl"
    rows = [
        {"id": "r1", "prompt": "What is 2+2?", "q_small": 0.98, "q_medium": 0.98, "q_frontier": 0.99},
        {"id": "r2", "prompt": "Write a Python LRU cache.", "q_small": 0.40, "q_medium": 0.92, "q_frontier": 0.95},
        {"id": "r3", "prompt": "Prove FLP impossibility.", "q_small": 0.10, "q_medium": 0.50, "q_frontier": 0.95},
    ]
    rb_file.write_text("\n".join(json.dumps(r) for r in rows), encoding="utf-8")
    loaded = load_routerbench_records(rb_file)
    assert [r.expected_tier for r in loaded] == ["local_small", "local_medium", "frontier_reasoning"]

    ci = bootstrap_ci([1.0] * 80 + [0.0] * 20, n_resamples=500, seed=42)
    assert 0.70 <= ci["ci_low"] <= ci["mean"] <= ci["ci_high"] <= 0.90


def test_ood_pareto_report_and_ci_gate_pass(tmp_path: Path) -> None:
    report = run_ood_and_pareto_suite(seed=42, n_bootstrap=200)
    write_pareto_reports(report, tmp_path)
    assert (tmp_path / "ood_pareto_report.json").is_file()
    assert (tmp_path / "ood_pareto_summary.csv").is_file()
    assert (tmp_path / "ood_pareto_report.md").is_file()

    passed, summary = run_ci_gate()
    assert passed, f"CI gate failed: {summary}"
    assert summary["fast_stage1_int8"]["ood_accuracy"] >= 0.80
    assert summary["safety"]["injection_recall"] >= 0.90
    assert summary["safety"]["benign_fpr"] <= 0.05


@pytest.mark.asyncio
async def test_live_study_blocks_without_confirm_and_runs_dry_run_offline() -> None:
    blocked = await run_live_study(dry_run_offline=False, confirm_live_spend=False, limit=5)
    assert blocked["status"] == "blocked_requires_authorized_api_key_and_gpu"

    dry = await run_live_study(dry_run_offline=True, limit=15)
    assert dry["status"] == "dry_run_offline_verified"
    assert dry["measured_gemini_api_cost_usd"] == 0.0
    assert dry["results"]["fast_stage1_int8"]["accuracy"] > 0.0
