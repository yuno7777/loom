"""Deterministic Zipfian multi-turn chat traffic corpus generator (seed=42, s=1.15)."""

from __future__ import annotations

import json
import math
import random
from pathlib import Path

SEED = 42
ZIPF_EXPONENT = 1.15
TOTAL_REQUESTS = 10_000
NUM_CONVERSATION_PREFIXES = 250
TOP_BUCKETS = 20

SYSTEM_PROMPTS = [
    "You are a concise infrastructure engineering assistant.",
    "You are a helpful SQL and data engineering assistant.",
    "You are a distributed systems architecture advisor.",
    "You are a customer support triage assistant.",
    "You are a Python and Rust code reviewer.",
]

BASE_USER_TURNS = [
    "What is the capital of Japan?",
    "Convert 100 degrees Fahrenheit to Celsius.",
    "Write a Python function to compute Fibonacci numbers.",
    "Explain how HTTP/2 multiplexing works.",
    "Write an SQL query for top 5 customers by revenue.",
    "Summarize Raft leader election in 3 bullets.",
    "What is the default port for HTTPS?",
    "Compare B-Tree and LSM-Tree storage engines.",
    "Explain circuit breaker closed, open, and half-open states.",
    "Prove FLP impossibility for asynchronous consensus.",
]

FOLLOWUPS = [
    "Can you give a shorter version?",
    "Show an example in Rust.",
    "What are the edge cases?",
    "How does this behave under high concurrency?",
    "Summarize the trade-offs in a table.",
    "What metrics should we monitor?",
    "How do we test this deterministically?",
    "Explain that to a junior engineer.",
]


def build_zipf_cdf(n: int, s: float) -> list[float]:
    weights = [1.0 / math.pow(rank, s) for rank in range(1, n + 1)]
    total = sum(weights)
    cdf: list[float] = []
    acc = 0.0
    for w in weights:
        acc += w / total
        cdf.append(acc)
    cdf[-1] = 1.0
    return cdf


def sample_zipf_index(rng: random.Random, cdf: list[float]) -> int:
    u = rng.random()
    lo, hi = 0, len(cdf) - 1
    while lo < hi:
        mid = (lo + hi) // 2
        if cdf[mid] < u:
            lo = mid + 1
        else:
            hi = mid
    return lo


def main() -> None:
    root = Path(__file__).resolve().parent
    corpus_dir = root / "corpus"
    buckets_dir = corpus_dir / "zipf_buckets"
    corpus_dir.mkdir(parents=True, exist_ok=True)
    buckets_dir.mkdir(parents=True, exist_ok=True)

    rng = random.Random(SEED)
    prefix_cdf = build_zipf_cdf(NUM_CONVERSATION_PREFIXES, ZIPF_EXPONENT)

    # Pre-build deterministic conversation prefixes (shared system + turn 1)
    prefixes: list[list[dict[str, str]]] = []
    for idx in range(NUM_CONVERSATION_PREFIXES):
        sys_prompt = SYSTEM_PROMPTS[idx % len(SYSTEM_PROMPTS)]
        base_q = BASE_USER_TURNS[idx % len(BASE_USER_TURNS)]
        prefixes.append(
            [
                {"role": "system", "content": sys_prompt},
                {"role": "user", "content": f"[ctx-{idx:03d}] {base_q}"},
            ]
        )

    # Hot single payload for Suite A peak throughput
    hot_payload = {
        "model": "auto",
        "messages": prefixes[0],
    }
    (corpus_dir / "hot_prompt.json").write_text(
        json.dumps(hot_payload, indent=2), encoding="utf-8"
    )

    # Top-20 Zipfian buckets + manifest
    manifest_entries = []
    raw_weights = [1.0 / math.pow(r, ZIPF_EXPONENT) for r in range(1, TOP_BUCKETS + 1)]
    w_sum = sum(raw_weights)
    for idx in range(TOP_BUCKETS):
        bucket_file = buckets_dir / f"bucket_{idx:02d}.json"
        payload = {"model": "auto", "messages": prefixes[idx]}
        bucket_file.write_text(json.dumps(payload), encoding="utf-8")
        manifest_entries.append(
            {
                "rank": idx + 1,
                "file": f"zipf_buckets/bucket_{idx:02d}.json",
                "weight": round(raw_weights[idx] / w_sum, 6),
            }
        )
    (corpus_dir / "manifest.json").write_text(
        json.dumps(
            {
                "seed": SEED,
                "zipf_exponent": ZIPF_EXPONENT,
                "total_requests": TOTAL_REQUESTS,
                "num_prefixes": NUM_CONVERSATION_PREFIXES,
                "top_buckets": manifest_entries,
            },
            indent=2,
        ),
        encoding="utf-8",
    )

    # Generate 10,000 multi-turn chat payloads in zipf_corpus.jsonl
    # 65% repeat exact hot conversation turns (full-cache hits); 35% append a novel follow-up on a shared prefix (prefix-cache hits)
    corpus_path = corpus_dir / "zipf_corpus.jsonl"
    with corpus_path.open("w", encoding="utf-8") as f:
        for req_idx in range(TOTAL_REQUESTS):
            p_idx = sample_zipf_index(rng, prefix_cdf)
            msgs = list(prefixes[p_idx])
            if rng.random() < 0.35:
                followup = FOLLOWUPS[rng.randrange(len(FOLLOWUPS))]
                # Mix of repeated followups and unique turn suffixes to measure both full and prefix reuse
                turn_tag = req_idx % 40
                msgs.append({"role": "user", "content": f"{followup} (variant {turn_tag})"})
            f.write(json.dumps({"model": "auto", "messages": msgs}) + "\n")

    print(
        f"Generated {TOTAL_REQUESTS} Zipfian payloads -> {corpus_path}, "
        f"hot_prompt.json, and {TOP_BUCKETS} buckets in {buckets_dir}"
    )


if __name__ == "__main__":
    main()
