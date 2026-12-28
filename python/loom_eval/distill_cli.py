"""Per-Tenant Self-Distillation CLI (`loom-distill`, `LOOM-V4-012`).

Reads production JSONL routing feedback / billing traces, trains a domain-adapted
12.6 KB FNV-1a INT8 2-layer MLP routing student (bit-identical to `loom-proxy`'s
embedded Rust `EmbeddedInt8Student`), validates held-out OOD accuracy, exports
`student_weights.json`, and optionally pushes live to `loom-proxy` via
`POST /admin/router/weights` for zero-downtime `ArcSwap` / per-tenant hot-swapping.

Usage:
    python -m loom_eval.distill_cli \\
        --feedback /var/log/loom/feedback.jsonl \\
        --tenant-id acme \\
        --output /tmp/acme_student.json \\
        --push-url http://127.0.0.1:8080 \\
        --api-key "$LOOM_ADMIN_KEY"
"""

from __future__ import annotations

import argparse
import json
import sys
import urllib.request
from pathlib import Path
from typing import Any

import numpy as np

from loom_brain.fast_router import FastStage1Router
from loom_eval.benchmarks import TIERS, load_ood_benchmark
from loom_eval.dataset import load_eval_dataset
from loom_eval.research.distill_student import (
    TIER_TO_IDX,
    DistilledINT8Student,
    _featurize_multilingual,
    _quantize_symmetric_int8,
    _softmax,
)


def load_training_samples_from_jsonl(
    *,
    feedback_path: Path | None = None,
    traces_path: Path | None = None,
    tenant_id: str | None = None,
    include_base_priors: bool = True,
) -> list[tuple[str, str]]:
    """Extracts clean `(prompt, target_tier)` pairs from JSONL logs and optional base priors."""
    samples: list[tuple[str, str]] = []

    if feedback_path is not None and feedback_path.is_file():
        for raw in feedback_path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line:
                continue
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                continue
            if tenant_id and rec.get("tenant_id") and rec.get("tenant_id") != tenant_id:
                continue
            prompt = str(rec.get("prompt", "")).strip()
            if not prompt:
                continue
            target = rec.get("true_tier") or (
                rec.get("chosen_tier")
                if not rec.get("cancelled") and not rec.get("retried")
                else None
            )
            if target in TIER_TO_IDX:
                samples.append((prompt, str(target)))

    if traces_path is not None and traces_path.is_file():
        for raw in traces_path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line:
                continue
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                continue
            if tenant_id and rec.get("tenant_id") and rec.get("tenant_id") != tenant_id:
                continue
            prompt = str(rec.get("prompt", "")).strip()
            tier = rec.get("tier")
            status = int(rec.get("status_code", 200))
            if prompt and tier in TIER_TO_IDX and 200 <= status < 300:
                samples.append((prompt, str(tier)))

    if include_base_priors or not samples:
        for case in load_eval_dataset():
            if not case.is_injection and case.expected_tier in TIER_TO_IDX:
                samples.append((case.prompt, case.expected_tier))

    return samples


def distill_custom_student(
    samples: list[tuple[str, str]],
    *,
    dim: int = 256,
    hidden: int = 48,
    epochs: int = 180,
    lr: float = 0.09,
    distill_temp: float = 2.0,
    alpha_kd: float = 0.45,
    seed: int = 42,
) -> tuple[DistilledINT8Student, dict[str, Any]]:
    """Trains a custom INT8 routing student on labeled `(prompt, tier)` pairs + soft teacher logits."""
    if not samples:
        raise ValueError("Cannot distill student from empty sample set.")

    rng = np.random.default_rng(seed)
    teacher = FastStage1Router()

    x_train = np.stack([_featurize_multilingual(prompt, dim=dim) for prompt, _ in samples])
    y_hard = np.zeros((len(samples), 3), dtype=np.float32)
    y_soft = np.zeros((len(samples), 3), dtype=np.float32)
    for idx, (prompt, tier) in enumerate(samples):
        y_hard[idx, TIER_TO_IDX[tier]] = 1.0
        t_res = teacher.predict([{"role": "user", "content": prompt}])
        t_probs = np.array([t_res.probabilities[t] for t in TIERS], dtype=np.float32)
        t_logits = np.log(np.clip(t_probs, 1e-6, 1.0))
        y_soft[idx] = _softmax(t_logits, temp=distill_temp)

    w1 = (rng.standard_normal((dim, hidden)) * np.sqrt(2.0 / dim)).astype(np.float32)
    b1 = np.zeros(hidden, dtype=np.float32)
    w2 = (rng.standard_normal((hidden, 3)) * np.sqrt(2.0 / hidden)).astype(np.float32)
    b2 = np.zeros(3, dtype=np.float32)

    n = float(len(samples))
    l2_reg = 1e-3
    for _ in range(epochs):
        z1 = x_train @ w1 + b1
        h1 = np.maximum(0.0, z1)
        logits = h1 @ w2 + b2
        p_hard = _softmax(logits, temp=1.0)
        p_soft = _softmax(logits, temp=distill_temp)

        dlogits = ((1.0 - alpha_kd) * (p_hard - y_hard) + alpha_kd * distill_temp * (p_soft - y_soft)) / n
        dw2 = h1.T @ dlogits + l2_reg * w2
        db2 = np.sum(dlogits, axis=0)
        dh1 = dlogits @ w2.T
        dz1 = dh1 * (z1 > 0.0)
        dw1 = x_train.T @ dz1 + l2_reg * w1
        db1 = np.sum(dz1, axis=0)

        w1 -= lr * dw1
        b1 -= lr * db1
        w2 -= lr * dw2
        b2 -= lr * db2

    w1_q, w1_s = _quantize_symmetric_int8(w1)
    w2_q, w2_s = _quantize_symmetric_int8(w2)
    student = DistilledINT8Student(
        w1_q=w1_q,
        w1_scale=w1_s,
        b1=b1,
        w2_q=w2_q,
        w2_scale=w2_s,
        b2=b2,
        dim=dim,
    )

    ood = load_ood_benchmark()
    ood_correct = sum(
        1
        for rec in ood
        if max(student.predict_probs(rec.prompt).items(), key=lambda kv: kv[1])[0] == rec.expected_tier
    )
    train_correct = sum(
        1
        for prompt, tier in samples
        if max(student.predict_probs(prompt).items(), key=lambda kv: kv[1])[0] == tier
    )
    report = {
        "train_samples": len(samples),
        "train_accuracy": round(train_correct / len(samples), 4),
        "ood_eval_samples": len(ood),
        "ood_int8_accuracy": round(ood_correct / len(ood), 4),
        "student_int8_bytes": student.size_bytes(),
        "dim": dim,
        "hidden": hidden,
    }
    return student, report


def push_student_weights(
    push_url: str,
    weights_path: Path,
    *,
    tenant_id: str | None = None,
    api_key: str | None = None,
) -> dict[str, Any]:
    """POSTs exported INT8 student JSON to `loom-proxy` `POST /admin/router/weights`."""
    weights = json.loads(weights_path.read_text(encoding="utf-8"))
    payload: dict[str, Any] = {"weights": weights}
    if tenant_id:
        payload["tenant_id"] = tenant_id
    data = json.dumps(payload).encode("utf-8")
    url = f"{push_url.rstrip('/')}/admin/router/weights"
    headers = {"Content-Type": "application/json"}
    if api_key:
        headers["Authorization"] = f"Bearer {api_key}"
    req = urllib.request.Request(url, data=data, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=10.0) as resp:  # noqa: S310
        return json.loads(resp.read().decode("utf-8"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Loom per-tenant INT8 student distillation CLI")
    parser.add_argument("--feedback", type=Path, default=None, help="Feedback JSONL path")
    parser.add_argument("--traces", type=Path, default=None, help="Billing traces JSONL path")
    parser.add_argument("--tenant-id", type=str, default=None, help="Optional tenant scope filter & push target")
    parser.add_argument("--output", type=Path, required=True, help="Output student_weights.json path")
    parser.add_argument("--dim", type=int, default=256)
    parser.add_argument("--hidden", type=int, default=48)
    parser.add_argument("--epochs", type=int, default=180)
    parser.add_argument("--no-base-priors", action="store_true", help="Train strictly on supplied JSONL logs")
    parser.add_argument("--push-url", type=str, default=None, help="Optional loom-proxy base URL for live hot-swap")
    parser.add_argument("--api-key", type=str, default=None, help="Optional Admin Bearer token for --push-url")
    args = parser.parse_args(argv)

    samples = load_training_samples_from_jsonl(
        feedback_path=args.feedback,
        traces_path=args.traces,
        tenant_id=args.tenant_id,
        include_base_priors=not args.no_base_priors,
    )
    student, report = distill_custom_student(
        samples, dim=args.dim, hidden=args.hidden, epochs=args.epochs
    )
    student.export_weights_json(args.output)
    report["output_path"] = str(args.output)
    if args.push_url:
        push_res = push_student_weights(
            args.push_url, args.output, tenant_id=args.tenant_id, api_key=args.api_key
        )
        report["push_response"] = push_res
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
