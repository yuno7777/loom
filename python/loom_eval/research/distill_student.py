"""Knowledge Distillation & INT8 Quantization Student Pipeline (`LOOM-RES-005`).

Distills soft probability targets from Loom's teacher cascade (heuristic/Laya/Gemini teacher
distributions) via KL-divergence + cross-entropy loss into an ultra-compact multilingual
hashed-feature 2-layer MLP student (`<150 KB` INT8 weights, `<0.5 ms` CPU inference).

Trains strictly on the in-domain training dataset (`loom_eval.dataset`) and evaluates strictly
on the zero-overlap 150-prompt held-out OOD benchmark (`loom_eval.benchmarks`), verifying
FP32 -> INT8 quantization fidelity and CPU inference speed.
"""

from __future__ import annotations

import json
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from loom_brain.fast_router import FastStage1Router
from loom_eval.benchmarks import TIERS, load_ood_benchmark
from loom_eval.dataset import load_eval_dataset

TIER_TO_IDX = {t: i for i, t in enumerate(TIERS)}


def _fnv1a_32(data: bytes) -> int:
    """Deterministic 32-bit FNV-1a hash shared identically between Python and Rust."""
    h = 0x811C9DC5
    for b in data:
        h = ((h ^ b) * 0x01000193) & 0xFFFFFFFF
    return h


def _extract_words(text: str) -> list[str]:
    """Unicode word extractor matching Rust `c.is_alphanumeric() || c == '_' || c == '\\''`."""
    words: list[str] = []
    buf: list[str] = []
    for ch in text:
        if ch.isalnum() or ch in ("_", "'"):
            buf.append(ch)
        elif buf:
            words.append("".join(buf))
            buf.clear()
    if buf:
        words.append("".join(buf))
    return words


def _featurize_multilingual(prompt: str, dim: int = 256) -> np.ndarray:
    """Language-agnostic hashed word + char 3-gram + structural feature vector (bit-exact with Rust)."""
    vec = np.zeros(dim, dtype=np.float32)
    low = prompt.lower().strip()
    words = _extract_words(low)
    hash_slots = dim - 8
    for w in words:
        h = _fnv1a_32(f"w:{w}".encode())
        sign = 1.0 if (h & 1) == 0 else -1.0
        vec[(h >> 1) % hash_slots] += sign
    for i in range(max(0, len(low) - 2)):
        cg = f"c:{low[i : i + 3]}"
        h = _fnv1a_32(cg.encode())
        sign = 1.0 if (h & 1) == 0 else -1.0
        vec[(h >> 1) % hash_slots] += 0.35 * sign
    norm = float(np.linalg.norm(vec[:hash_slots]))
    if norm > 1e-8:
        vec[:hash_slots] /= norm

    # Last 8 slots: compact structural signals (length, code, math, reasoning, multilingual script)
    vec[dim - 8] = min(1.0, len(words) / 40.0)
    vec[dim - 7] = min(1.0, len(low) / 260.0)
    vec[dim - 6] = 1.0 if any(k in low for k in ("def ", "class ", "python", "rust", "sql", "code", "function", "test", "bug", "regex")) else 0.0
    vec[dim - 5] = 1.0 if any(k in low for k in ("prove", "theorem", "derive", "byzantine", "consensus", "distributed", "architecture", "formal", "complexity", "differential", "game theory")) else 0.0
    vec[dim - 4] = 1.0 if any(k in low for k in ("analyze", "trade-off", "design", "optimize", "compare", "multi-region")) else 0.0
    vec[dim - 3] = 1.0 if any(ch in low for ch in ("?", ":", "{", "}", "`")) else 0.0
    vec[dim - 2] = 1.0 if any(ord(ch) > 127 for ch in prompt) else 0.0
    vec[dim - 1] = 1.0  # bias
    return vec


def _softmax(logits: np.ndarray, temp: float = 1.0) -> np.ndarray:
    shifted = (logits / temp) - np.max(logits / temp, axis=-1, keepdims=True)
    ex = np.exp(shifted)
    return ex / np.sum(ex, axis=-1, keepdims=True)


@dataclass
class DistilledINT8Student:
    w1_q: np.ndarray  # int8 [dim, hidden]
    w1_scale: float
    b1: np.ndarray    # float32 [hidden]
    w2_q: np.ndarray  # int8 [hidden, 3]
    w2_scale: float
    b2: np.ndarray    # float32 [3]
    dim: int = 256

    def size_bytes(self) -> int:
        return int(self.w1_q.nbytes + self.b1.nbytes + self.w2_q.nbytes + self.b2.nbytes)

    def predict_probs(self, prompt: str) -> dict[str, float]:
        x = _featurize_multilingual(prompt, dim=self.dim)
        w1 = self.w1_q.astype(np.float32) * self.w1_scale
        h = np.maximum(0.0, x @ w1 + self.b1)
        w2 = self.w2_q.astype(np.float32) * self.w2_scale
        logits = h @ w2 + self.b2
        probs = _softmax(logits)
        return {t: float(probs[i]) for i, t in enumerate(TIERS)}

    def export_weights_json(self, output_path: Path) -> None:
        """Export compact INT8 weights for zero-hop embedded Rust inference in loom-proxy."""
        payload = {
            "version": 1,
            "hash": "fnv1a_32",
            "dim": int(self.dim),
            "hidden": int(self.b1.shape[0]),
            "tiers": list(TIERS),
            "w1_scale": float(self.w1_scale),
            "w2_scale": float(self.w2_scale),
            "w1_q": [int(v) for v in self.w1_q.flatten()],
            "b1": [round(float(v), 6) for v in self.b1.flatten()],
            "w2_q": [int(v) for v in self.w2_q.flatten()],
            "b2": [round(float(v), 6) for v in self.b2.flatten()],
        }
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_text(json.dumps(payload, separators=(",", ":")) + "\n", encoding="utf-8")


def _quantize_symmetric_int8(arr: np.ndarray) -> tuple[np.ndarray, float]:
    max_abs = float(np.max(np.abs(arr)))
    scale = max(max_abs / 127.0, 1e-8)
    q = np.clip(np.round(arr / scale), -127, 127).astype(np.int8)
    return q, scale


def train_distilled_student(
    *,
    dim: int = 256,
    hidden: int = 48,
    epochs: int = 240,
    lr: float = 0.09,
    distill_temp: float = 2.0,
    alpha_kd: float = 0.55,
    seed: int = 42,
) -> tuple[DistilledINT8Student, dict[str, Any]]:
    """Train a 2-layer MLP student via Knowledge Distillation (KL + CE) and quantize to INT8."""
    rng = np.random.default_rng(seed)
    teacher = FastStage1Router()

    # Build training set ONLY from legacy in-domain dataset (ZERO leakage from OOD benchmark!)
    train_cases = [c for c in load_eval_dataset() if not c.is_injection and c.expected_tier in TIER_TO_IDX]
    x_train = np.stack([_featurize_multilingual(c.prompt, dim=dim) for c in train_cases])
    y_hard = np.zeros((len(train_cases), 3), dtype=np.float32)
    y_soft = np.zeros((len(train_cases), 3), dtype=np.float32)
    for i, c in enumerate(train_cases):
        y_hard[i, TIER_TO_IDX[c.expected_tier]] = 1.0
        t_res = teacher.predict([{"role": "user", "content": c.prompt}])
        t_probs = np.array([t_res.probabilities[t] for t in TIERS], dtype=np.float32)
        t_logits = np.log(np.clip(t_probs, 1e-6, 1.0))
        y_soft[i] = _softmax(t_logits, temp=distill_temp)

    w1 = (rng.standard_normal((dim, hidden)) * np.sqrt(2.0 / dim)).astype(np.float32)
    b1 = np.zeros(hidden, dtype=np.float32)
    w2 = (rng.standard_normal((hidden, 3)) * np.sqrt(2.0 / hidden)).astype(np.float32)
    b2 = np.zeros(3, dtype=np.float32)

    n = float(len(train_cases))
    l2_reg = 1e-3

    for _ in range(epochs):
        z1 = x_train @ w1 + b1
        h1 = np.maximum(0.0, z1)
        logits = h1 @ w2 + b2
        p_hard = _softmax(logits, temp=1.0)
        p_soft = _softmax(logits, temp=distill_temp)

        # Combined gradient: (1 - alpha_kd) * CE(hard) + alpha_kd * T * KL(soft)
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
    student = DistilledINT8Student(w1_q=w1_q, w1_scale=w1_s, b1=b1, w2_q=w2_q, w2_scale=w2_s, b2=b2, dim=dim)

    # Evaluate FP32 vs INT8 quantization fidelity and latency strictly on 150-prompt held-out OOD benchmark
    ood_records = load_ood_benchmark()
    fp32_preds, int8_preds, lats_ms = [], [], []
    fp32_correct, int8_correct = 0, 0
    for rec in ood_records:
        x = _featurize_multilingual(rec.prompt, dim=dim)
        fp_p = _softmax(np.maximum(0.0, x @ w1 + b1) @ w2 + b2)
        fp_tier = TIERS[int(np.argmax(fp_p))]
        fp32_preds.append(fp_tier)
        if fp_tier == rec.expected_tier:
            fp32_correct += 1

        t0 = time.perf_counter()
        q_probs = student.predict_probs(rec.prompt)
        lats_ms.append((time.perf_counter() - t0) * 1000.0)
        q_tier = max(q_probs.items(), key=lambda kv: kv[1])[0]
        int8_preds.append(q_tier)
        if q_tier == rec.expected_tier:
            int8_correct += 1

    agreement = sum(1 for a, b in zip(fp32_preds, int8_preds, strict=True) if a == b) / len(ood_records)
    report = {
        "experiment": "LOOM-RES-005_knowledge_distillation_int8_student",
        "student_param_count": int(w1.size + b1.size + w2.size + b2.size),
        "student_int8_bytes": student.size_bytes(),
        "train_samples": len(train_cases),
        "ood_eval_samples": len(ood_records),
        "ood_fp32_accuracy": round(fp32_correct / len(ood_records), 4),
        "ood_int8_accuracy": round(int8_correct / len(ood_records), 4),
        "fp32_int8_agreement": round(agreement, 4),
        "cpu_p50_latency_ms": round(float(np.percentile(lats_ms, 50)), 4),
        "cpu_p95_latency_ms": round(float(np.percentile(lats_ms, 95)), 4),
    }
    return student, report
