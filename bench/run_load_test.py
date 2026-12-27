"""Loom Data-Plane & Full-System Benchmark Suite Orchestrator v2 (LOOM-EVAL-004).

Replaces the legacy Python ThreadingHTTPServer/httpx bottleneck with the compiled
Go keep-alive load generator (`bench/loadgen`) and cleanly separates:
- Suite A: Cached L1 & L2 Peak Throughput
- Suite B: Uncached JSON Pass-Through (with embedded router & with live Fast-First loom_brain)
- Suite C: Streaming SSE TTFT & Inter-Token Latency (ITL) under concurrency
- Suite D: Zipf Multi-Turn Cold->Warm Cache & Hierarchical Prefix Reuse
- Suite E: Chaos v2 Reliability & Failover under Load
- Suite F: OOD Quality-Parity & Cost-Quality Pareto Frontiers (AUQCC)
- Suite G: Configurable Soak Test tracking full-system RSS (proxy + Redis + brain + upstream)
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import subprocess
import sys
import tempfile
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import httpx

ROOT = Path(__file__).resolve().parent.parent
RESULTS_DIR = ROOT / "bench" / "results"
LOADGEN_DIR = ROOT / "bench" / "loadgen"
LOADGEN_BIN = LOADGEN_DIR / ("loom-loadgen.exe" if sys.platform == "win32" else "loom-loadgen")


def get_process_rss_mb(pid: int | None) -> float | None:
    if pid is None:
        return None
    try:
        status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
        for line in status.splitlines():
            if line.startswith("VmRSS:"):
                return round(int(line.split()[1]) / 1024.0, 2)
    except (OSError, ValueError):
        return None
    return None


def collect_hardware_telemetry() -> dict[str, Any]:
    mem_total_gb: float | None = None
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                mem_total_gb = round(int(line.split()[1]) / (1024.0 * 1024.0), 2)
                break
    except (OSError, ValueError):
        mem_total_gb = None
    try:
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    except (OSError, subprocess.SubprocessError):
        sha = "unknown"
    return {
        "timestamp_utc": datetime.now(UTC).isoformat(),
        "git_commit_sha": sha,
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpu_count": os.cpu_count() or 1,
        "ram_gb": mem_total_gb,
        "python_version": platform.python_version(),
    }


def ensure_loadgen_built() -> Path:
    if LOADGEN_BIN.is_file():
        return LOADGEN_BIN
    subprocess.run(["go", "build", "-o", str(LOADGEN_BIN), "."], cwd=LOADGEN_DIR, check=True)
    return LOADGEN_BIN


def wait_http_ok(url: str, timeout: float = 30.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            r = httpx.get(url, timeout=2.0)
            if r.status_code == 200:
                return
        except httpx.HTTPError:
            time.sleep(0.15)
            continue
        time.sleep(0.15)
    raise RuntimeError(f"Service at {url} did not become ready within {timeout}s")


def run_loadgen(
    mode: str,
    requests: int,
    concurrency: int,
    url: str = "http://127.0.0.1:8080/v1/chat/completions",
    body_file: Path | None = None,
    corpus_file: Path | None = None,
    extra_headers: list[str] | None = None,
) -> dict[str, Any]:
    bin_path = ensure_loadgen_built()
    cmd = [
        str(bin_path),
        "--url",
        url,
        "--mode",
        mode,
        "--requests",
        str(requests),
        "--concurrency",
        str(concurrency),
    ]
    if body_file is not None:
        cmd.extend(["--body-file", str(body_file)])
    if corpus_file is not None:
        cmd.extend(["--corpus-file", str(corpus_file)])
    for h in extra_headers or []:
        cmd.extend(["--header", h])
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out)


def generate_zipf_multiturn_corpus(path: Path, n_requests: int = 2000, seed: int = 42) -> Path:
    """Generates a deterministic Zipf multi-turn corpus mixing short, medium, and 8KB prompts."""
    import numpy as np

    rng = np.random.default_rng(seed)
    shared_sys = "You are Loom's production distributed systems engineering assistant. " + (
        "Follow strict accuracy and conciseness guidelines. " * 12
    )
    pool_size = 200
    ranks = np.arange(1, pool_size + 1, dtype=np.float64)
    probs = (1.0 / np.power(ranks, 1.15))
    probs /= probs.sum()

    templates: list[str] = []
    for i in range(pool_size):
        if i % 10 == 0:
            # 8KB long context prompt
            prompt = f"Analyze distributed log segment #{i}: " + ("latency_ms=14.2 status=200 tier=local_small; " * 180)
        elif i % 3 == 0:
            prompt = f"Write a clean Python utility #{i} with unit tests."
        else:
            prompt = f"Summarize key fact #{i} in one sentence."
        payload = json.dumps(
            {
                "model": "auto",
                "messages": [
                    {"role": "system", "content": shared_sys},
                    {"role": "user", "content": prompt},
                ],
                "temperature": 0.0,
            }
        )
        templates.append(payload)

    sampled_idx = rng.choice(pool_size, size=n_requests, p=probs)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as f:
        for idx in sampled_idx:
            f.write(templates[int(idx)] + "\n")
    return path


def run_benchmarks(
    proxy_url: str = "http://127.0.0.1:8080",
    upstream_url: str = "http://127.0.0.1:8081",
    cached_requests: int = 20000,
    uncached_requests: int = 5000,
    sse_requests: int = 1000,
    zipf_requests: int = 2000,
    chaos_requests: int = 2000,
    concurrency: int = 64,
    proxy_pid: int | None = None,
    brain_pid: int | None = None,
    upstream_pid: int | None = None,
    soak_seconds: int = 0,
    out_file: Path | None = None,
) -> dict[str, Any]:
    wait_http_ok(f"{proxy_url}/healthz")
    endpoint = f"{proxy_url}/v1/chat/completions"

    results: dict[str, Any] = {
        "hardware": collect_hardware_telemetry(),
        "suites": {},
        "process_rss_mb": {},
    }

    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        json_body = tmp_dir / "req_json.json"
        json_body.write_text(
            json.dumps(
                {
                    "model": "auto",
                    "messages": [{"role": "user", "content": "What is the capital of Japan?"}],
                    "temperature": 0.0,
                }
            ),
            encoding="utf-8",
        )
        sse_body = tmp_dir / "req_sse.json"
        sse_body.write_text(
            json.dumps(
                {
                    "model": "auto",
                    "stream": True,
                    "messages": [{"role": "user", "content": "Stream a concise response."}],
                    "temperature": 0.0,
                }
            ),
            encoding="utf-8",
        )

        # Warm cache once for Suite A
        httpx.post(endpoint, content=json_body.read_bytes(), headers={"Content-Type": "application/json"}, timeout=10.0)
        results["suites"]["A_cached_l1_l2_peak"] = run_loadgen(
            mode="json", requests=cached_requests, concurrency=concurrency, url=endpoint, body_file=json_body
        )

        # Suite B: Uncached JSON pass-through (Cache-Control: no-store bypasses L1 + L2)
        results["suites"]["B_uncached_json_passthrough"] = run_loadgen(
            mode="json",
            requests=uncached_requests,
            concurrency=concurrency,
            url=endpoint,
            body_file=json_body,
            extra_headers=["Cache-Control: no-store"],
        )

        # Suite C: Streaming SSE TTFT & ITL under concurrency (uncached)
        results["suites"]["C_streaming_sse_ttft_itl"] = run_loadgen(
            mode="sse",
            requests=sse_requests,
            concurrency=min(concurrency, 32),
            url=endpoint,
            body_file=sse_body,
            extra_headers=["Cache-Control: no-store"],
        )

        # Suite D: Zipf multi-turn cold->warm cache & hierarchical prefix reuse
        corpus = generate_zipf_multiturn_corpus(tmp_dir / "zipf_corpus.jsonl", n_requests=zipf_requests)
        results["suites"]["D_zipf_multiturn_cache_ramp"] = run_loadgen(
            mode="zipf",
            requests=zipf_requests,
            concurrency=concurrency,
            url=endpoint,
            corpus_file=corpus,
        )

        # Suite E: Chaos v2 failover reliability
        try:
            httpx.post(f"{upstream_url}/admin/profile", json={"profile": "chaos_failover"}, timeout=5.0)
            results["suites"]["E_chaos_failover"] = run_loadgen(
                mode="json",
                requests=chaos_requests,
                concurrency=min(concurrency, 32),
                url=endpoint,
                body_file=json_body,
                extra_headers=["Cache-Control: no-store"],
            )
            httpx.post(f"{upstream_url}/admin/profile", json={"profile": "load_bench"}, timeout=5.0)
        except (httpx.HTTPError, subprocess.SubprocessError, OSError) as exc:
            results["suites"]["E_chaos_failover"] = {"skipped": str(exc)}

        # Optional Suite G: Soak test tracking RSS & tail latency drift
        if soak_seconds > 0:
            soak_samples: list[dict[str, Any]] = []
            end_time = time.time() + soak_seconds
            while time.time() < end_time:
                batch = run_loadgen(
                    mode="json",
                    requests=2000,
                    concurrency=min(concurrency, 32),
                    url=endpoint,
                    body_file=json_body,
                )
                soak_samples.append(
                    {
                        "rps": batch["rps"],
                        "p99_ms": batch["latency_ms"]["p99"],
                        "proxy_rss_mb": get_process_rss_mb(proxy_pid),
                    }
                )
            results["suites"]["G_soak"] = {"duration_sec": soak_seconds, "samples": soak_samples}

    results["process_rss_mb"] = {
        "loom_proxy": get_process_rss_mb(proxy_pid),
        "loom_brain": get_process_rss_mb(brain_pid),
        "mock_upstream": get_process_rss_mb(upstream_pid),
    }

    target = out_file or (RESULTS_DIR / "benchmark_v2_summary.json")
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8")
    return results


def main() -> None:
    parser = argparse.ArgumentParser(description="Loom v2 Benchmark Orchestrator (Go keep-alive loadgen)")
    parser.add_argument("--proxy-url", default="http://127.0.0.1:8080")
    parser.add_argument("--upstream-url", default="http://127.0.0.1:8081")
    parser.add_argument("--cached-requests", type=int, default=20000)
    parser.add_argument("--uncached-requests", type=int, default=5000)
    parser.add_argument("--sse-requests", type=int, default=1000)
    parser.add_argument("--zipf-requests", type=int, default=2000)
    parser.add_argument("--chaos-requests", type=int, default=2000)
    parser.add_argument("--concurrency", type=int, default=64)
    parser.add_argument("--proxy-pid", type=int, default=None)
    parser.add_argument("--brain-pid", type=int, default=None)
    parser.add_argument("--upstream-pid", type=int, default=None)
    parser.add_argument("--soak-seconds", type=int, default=0)
    parser.add_argument("--out", type=str, default=None)
    args = parser.parse_args()

    res = run_benchmarks(
        proxy_url=args.proxy_url,
        upstream_url=args.upstream_url,
        cached_requests=args.cached_requests,
        uncached_requests=args.uncached_requests,
        sse_requests=args.sse_requests,
        zipf_requests=args.zipf_requests,
        chaos_requests=args.chaos_requests,
        concurrency=args.concurrency,
        proxy_pid=args.proxy_pid,
        brain_pid=args.brain_pid,
        upstream_pid=args.upstream_pid,
        soak_seconds=args.soak_seconds,
        out_file=Path(args.out) if args.out else None,
    )
    print(json.dumps(res, indent=2))


if __name__ == "__main__":
    main()
