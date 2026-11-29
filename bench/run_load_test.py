"""Orchestrates Phase 5 benchmarks:
- Suite A: High-volume peak throughput & proxy overhead (oha, up to 2M-5M requests) + RSS memory footprint
- Suite B: Zipfian multi-turn cache-reuse benchmark (10,000 requests @ concurrency 64)
- Suite C: Chaos failover under load (50,000 requests @ 50% primary-tier fault injection, zero drops)
- Suite D: loom_eval quality-parity & unit-economics suite
"""

from __future__ import annotations

import asyncio
import json
import os
import re
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import httpx
import numpy as np

ROOT = Path(__file__).resolve().parent.parent
RESULTS_DIR = ROOT / "bench" / "results"
CORPUS_DIR = ROOT / "bench" / "corpus"

sys.path.insert(0, str(ROOT / "python"))
from loom_brain.heuristics import classify_heuristic  # noqa: E402


def get_process_rss_mb(pid: int) -> float | None:
    """Reads process Resident Set Size (Working Set on Windows, VmRSS on Linux) in MB."""
    try:
        if sys.platform == "win32":
            out = subprocess.check_output(
                [
                    "powershell",
                    "-NoProfile",
                    "-Command",
                    f"(Get-Process -Id {pid} -ErrorAction SilentlyContinue).WorkingSet64",
                ],
                text=True,
                stderr=subprocess.DEVNULL,
            ).strip()
            if out.isdigit():
                return round(int(out) / (1024 * 1024), 2)
        else:
            status = Path(f"/proc/{pid}/status").read_text(encoding="utf-8")
            for line in status.splitlines():
                if line.startswith("VmRSS:"):
                    kb = int(line.split()[1])
                    return round(kb / 1024.0, 2)
    except Exception:
        return None
    return None


def make_fast_brain_server(force_tier: str | None = None) -> tuple[ThreadingHTTPServer, threading.Thread]:
    """Starts a fast local HTTP control-plane server for isolating Rust data-plane throughput."""

    class _Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            return

        def do_POST(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                req = json.loads(raw.decode("utf-8"))
            except Exception:
                req = {}
            if force_tier is not None:
                body = {
                    "tier": force_tier,
                    "decision_source": "heuristic_fallback",
                    "confidence": 0.95,
                    "blocked": False,
                    "injection_probability": 0.0,
                    "latency_ms": 0.05,
                }
            else:
                res = classify_heuristic(req.get("messages", []), req.get("has_multimodal", False))
                body = {
                    "tier": res.tier,
                    "decision_source": "heuristic_fallback",
                    "confidence": res.confidence,
                    "blocked": res.blocked,
                    "injection_probability": res.injection_probability,
                    "latency_ms": 0.05,
                }
            payload = json.dumps(body).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    srv = ThreadingHTTPServer(("127.0.0.1", 8000), _Handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, t


def wait_http_ok(url: str, timeout: float = 30.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            r = httpx.get(url, timeout=2.0)
            if r.status_code == 200:
                return
        except Exception:
            pass
        time.sleep(0.25)
    raise RuntimeError(f"Service at {url} did not become ready in {timeout}s")


def parse_prometheus_metrics(text: str) -> dict[str, float]:
    out: dict[str, float] = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        parts = line.rsplit(" ", 1)
        if len(parts) != 2:
            continue
        key, val = parts[0].strip(), parts[1].strip()
        try:
            out[key] = float(val)
        except ValueError:
            continue
    return out


def sum_metric_prefix(metrics: dict[str, float], prefix: str) -> float:
    return sum(v for k, v in metrics.items() if k == prefix or k.startswith(prefix + "{"))


def flush_redis() -> None:
    subprocess.run(["docker", "exec", "loom-redis", "redis-cli", "FLUSHDB"], check=True, stdout=subprocess.DEVNULL)


def run_oha(n: int, c: int, body_file: Path, extra_headers: list[str] | None = None) -> dict[str, Any]:
    cmd = [
        "oha",
        "--no-tui",
        "--output-format",
        "json",
        "-n",
        str(n),
        "-c",
        str(c),
        "-m",
        "POST",
        "-H",
        "Content-Type: application/json",
    ]
    for h in extra_headers or []:
        cmd.extend(["-H", h])
    cmd.extend(["-D", str(body_file), "http://127.0.0.1:8080/v1/chat/completions"])
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out)


async def run_zipf_replay(corpus_path: Path, concurrency: int = 64) -> dict[str, Any]:
    lines = [ln for ln in corpus_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
    sem = asyncio.Semaphore(concurrency)
    latencies_ms: list[float] = []
    cache_hits = 0
    cache_misses = 0
    ok_count = 0

    limits = httpx.Limits(max_connections=concurrency * 2, max_keepalive_connections=concurrency)
    async with httpx.AsyncClient(
        base_url="http://127.0.0.1:8080",
        timeout=30.0,
        limits=limits,
    ) as client:

        async def _send(raw_json: str) -> None:
            nonlocal cache_hits, cache_misses, ok_count
            async with sem:
                r = await client.post(
                    "/v1/chat/completions",
                    content=raw_json.encode("utf-8"),
                    headers={"Content-Type": "application/json"},
                )
                if r.status_code == 200:
                    ok_count += 1
                    st = r.headers.get("x-loom-cache", "MISS")
                    if st == "HIT":
                        cache_hits += 1
                    else:
                        cache_misses += 1
                    lat = float(r.headers.get("x-loom-latency-ms", "0.0"))
                    latencies_ms.append(lat)

        t0 = time.perf_counter()
        await asyncio.gather(*[_send(ln) for ln in lines])
        elapsed = time.perf_counter() - t0

    arr = np.array(latencies_ms, dtype=np.float64)
    return {
        "total_requests": len(lines),
        "ok_requests": ok_count,
        "elapsed_seconds": round(elapsed, 3),
        "rps": round(ok_count / elapsed, 2) if elapsed > 0 else 0.0,
        "client_observed_cache_hits": cache_hits,
        "client_observed_cache_misses": cache_misses,
        "proxy_overhead_p50_ms": round(float(np.percentile(arr, 50)), 3) if len(arr) else 0.0,
        "proxy_overhead_p95_ms": round(float(np.percentile(arr, 95)), 3) if len(arr) else 0.0,
        "proxy_overhead_p99_ms": round(float(np.percentile(arr, 99)), 3) if len(arr) else 0.0,
    }


def bin_path(name: str) -> str:
    exe = f"{name}.exe" if sys.platform == "win32" else name
    return str(ROOT / "target" / "release" / exe)


def main() -> None:
    RESULTS_DIR.mkdir(parents=True, exist_ok=True)
    if not (CORPUS_DIR / "hot_prompt.json").exists():
        subprocess.run([sys.executable, str(ROOT / "bench" / "generate_zipf_corpus.py")], check=True)

    env = os.environ.copy()
    env["LOOM_BRAIN_URL"] = "http://127.0.0.1:8000"
    env["LOOM_REDIS_URL"] = "redis://127.0.0.1:6379"
    env["LOOM_UPSTREAM_URL"] = "http://127.0.0.1:8081"
    env["LOOM_PROXY_PORT"] = "8080"
    env["LOOM_UPSTREAM_PORT"] = "8081"
    env["LOOM_ROUTING_POLICY_PATH"] = str(ROOT / "configs" / "routing_policy.yaml")
    env["LOOM_CHAOS_PROFILE_PATH"] = str(ROOT / "configs" / "chaos_profile.yaml")
    env["RUST_LOG"] = "warn"

    procs: list[subprocess.Popen] = []
    brain_srv: ThreadingHTTPServer | None = None

    try:
        # Start fast brain for data-plane suites A/B/C
        brain_srv, _ = make_fast_brain_server(force_tier=None)

        p_up = subprocess.Popen([bin_path("mock-upstream")], cwd=str(ROOT), env=env)
        procs.append(p_up)
        wait_http_ok("http://127.0.0.1:8081/healthz")

        # Switch mock-upstream to load_bench (zero artificial sleep)
        r = httpx.post("http://127.0.0.1:8081/admin/profile", json={"profile": "load_bench"})
        r.raise_for_status()

        p_proxy = subprocess.Popen([bin_path("loom-proxy")], cwd=str(ROOT), env=env)
        procs.append(p_proxy)
        wait_http_ok("http://127.0.0.1:8080/healthz")

        # ---------------- SUITE A: Peak Throughput & Memory Footprint ----------------
        print("=== Suite A: High-Volume Peak Throughput (oha) ===", flush=True)
        flush_redis()
        hot_prompt = CORPUS_DIR / "hot_prompt.json"
        # Warm up cache with 1 request
        warm = httpx.post(
            "http://127.0.0.1:8080/v1/chat/completions",
            content=hot_prompt.read_bytes(),
            headers={"Content-Type": "application/json"},
        )
        assert warm.status_code == 200

        rss_before = get_process_rss_mb(p_proxy.pid)
        print(f"Pilot 100k oha run (RSS before: {rss_before} MB)...", flush=True)
        pilot = run_oha(100_000, 256, hot_prompt)
        pilot_rps = float(pilot["summary"]["requestsPerSec"])
        print(f"Pilot 100k RPS: {pilot_rps:,.1f}", flush=True)

        target_n = int(os.getenv("LOOM_BENCH_REQUESTS", "2000000"))
        est_seconds = target_n / max(pilot_rps, 1.0)
        if est_seconds > 840.0:
            # Guardrail: keep within 15 minutes while recording exact honest count
            target_n = max(250_000, int(pilot_rps * 600))
            print(f"Adjusted target requests to {target_n:,} to stay within 15m guardrail", flush=True)
        else:
            print(f"Running full {target_n:,} requests (est. {est_seconds:.1f}s)...", flush=True)

        peak_rss = rss_before or 0.0
        stop_sampler = threading.Event()

        def _sample_rss() -> None:
            nonlocal peak_rss
            while not stop_sampler.is_set():
                val = get_process_rss_mb(p_proxy.pid)
                if val is not None and val > peak_rss:
                    peak_rss = val
                time.sleep(0.5)

        sampler = threading.Thread(target=_sample_rss, daemon=True)
        sampler.start()
        try:
            suite_a = run_oha(target_n, 256, hot_prompt)
        finally:
            stop_sampler.set()
            sampler.join(timeout=2.0)

        rss_after = get_process_rss_mb(p_proxy.pid)
        if rss_after and rss_after > peak_rss:
            peak_rss = rss_after

        suite_a["loom_bench_meta"] = {
            "requested_n": target_n,
            "concurrency": 256,
            "pilot_100k_rps": round(pilot_rps, 2),
        }
        (RESULTS_DIR / "oha_peak_2m.json").write_text(json.dumps(suite_a, indent=2), encoding="utf-8")
        mem_profile = {
            "process": "loom-proxy",
            "pid": p_proxy.pid,
            "requests_served": target_n,
            "rss_before_mb": rss_before,
            "rss_peak_mb": round(peak_rss, 2),
            "rss_after_mb": rss_after,
        }
        (RESULTS_DIR / "memory_footprint.json").write_text(json.dumps(mem_profile, indent=2), encoding="utf-8")
        print(
            f"Suite A DONE: n={target_n:,} RPS={suite_a['summary']['requestsPerSec']:,.1f} "
            f"successRate={suite_a['summary']['successRate']:.6f} peak_rss={peak_rss:.2f}MB",
            flush=True,
        )

        # ---------------- SUITE B: Zipfian Multi-Turn Cache-Reuse ----------------
        print("=== Suite B: Zipfian Multi-Turn Cache-Reuse (10,000 reqs) ===", flush=True)
        flush_redis()
        m_before = parse_prometheus_metrics(httpx.get("http://127.0.0.1:8080/metrics").text)
        zipf_stats = asyncio.run(run_zipf_replay(CORPUS_DIR / "zipf_corpus.jsonl", concurrency=64))
        m_after = parse_prometheus_metrics(httpx.get("http://127.0.0.1:8080/metrics").text)

        hits_delta = m_after.get("loom_cache_hits_total", 0.0) - m_before.get("loom_cache_hits_total", 0.0)
        misses_delta = m_after.get("loom_cache_misses_total", 0.0) - m_before.get("loom_cache_misses_total", 0.0)
        prefix_delta = m_after.get("loom_prefix_cache_hits_total", 0.0) - m_before.get("loom_prefix_cache_hits_total", 0.0)
        cost_delta = m_after.get("loom_cost_saved_usd_total", 0.0) - m_before.get("loom_cost_saved_usd_total", 0.0)
        total_cache_ops = hits_delta + misses_delta

        suite_b = {
            **zipf_stats,
            "prometheus_cache_hits": int(hits_delta),
            "prometheus_cache_misses": int(misses_delta),
            "prometheus_prefix_cache_hits": int(prefix_delta),
            "full_cache_hit_rate_pct": round((hits_delta / total_cache_ops) * 100.0, 2) if total_cache_ops else 0.0,
            "prefix_cache_hit_rate_on_misses_pct": round((prefix_delta / misses_delta) * 100.0, 2) if misses_delta else 0.0,
            "total_cost_saved_usd": round(cost_delta, 6),
        }
        (RESULTS_DIR / "zipf_cache_bench.json").write_text(json.dumps(suite_b, indent=2), encoding="utf-8")
        print(
            f"Suite B DONE: full_hit_rate={suite_b['full_cache_hit_rate_pct']}% "
            f"prefix_hit_on_miss={suite_b['prefix_cache_hit_rate_on_misses_pct']}% "
            f"p50={suite_b['proxy_overhead_p50_ms']}ms p99={suite_b['proxy_overhead_p99_ms']}ms "
            f"saved=${suite_b['total_cost_saved_usd']}",
            flush=True,
        )

        # ---------------- SUITE C: Chaos Failover Under Load (50,000 reqs) ----------------
        print("=== Suite C: Chaos Failover Under Load (50,000 reqs, 50% primary faults) ===", flush=True)
        # Switch brain to always route to local_small so all 50k hit the fault-injected primary tier
        brain_srv.shutdown()
        brain_srv.server_close()
        brain_srv, _ = make_fast_brain_server(force_tier="local_small")

        r = httpx.post("http://127.0.0.1:8081/admin/profile", json={"profile": "chaos_failover"})
        r.raise_for_status()
        m_c_before = parse_prometheus_metrics(httpx.get("http://127.0.0.1:8080/metrics").text)

        suite_c = run_oha(50_000, 64, hot_prompt, extra_headers=["X-Loom-Cache-Bypass: true"])
        m_c_after = parse_prometheus_metrics(httpx.get("http://127.0.0.1:8080/metrics").text)
        failover_delta = sum_metric_prefix(m_c_after, "loom_failover_total") - sum_metric_prefix(
            m_c_before, "loom_failover_total"
        )
        suite_c["loom_failover_events"] = int(failover_delta)
        (RESULTS_DIR / "oha_chaos_failover.json").write_text(json.dumps(suite_c, indent=2), encoding="utf-8")

        ok_200 = suite_c.get("statusCodeDistribution", {}).get("200", 0)
        print(
            f"Suite C DONE: 200_OK={ok_200}/50000 failovers={int(failover_delta)} "
            f"RPS={suite_c['summary']['requestsPerSec']:,.1f}",
            flush=True,
        )
        assert ok_200 == 50_000, f"Expected 50000 HTTP 200 responses, got {ok_200}"
        assert failover_delta > 0, "Expected loom_failover_total > 0 during chaos_failover"

    finally:
        if brain_srv is not None:
            brain_srv.shutdown()
            brain_srv.server_close()
        for p in procs:
            try:
                p.terminate()
                p.wait(timeout=5)
            except Exception:
                try:
                    p.kill()
                except Exception:
                    pass

    # ---------------- SUITE D: loom_eval Quality-Parity & Unit-Economics ----------------
    print("=== Suite D: loom_eval Quality-Parity & Unit-Economics ===", flush=True)
    subprocess.run(
        [sys.executable, "-m", "loom_eval.runner", "--output-dir", str(RESULTS_DIR)],
        cwd=str(ROOT / "python"),
        check=True,
    )
    print("\nALL PHASE 5 BENCHMARK SUITES COMPLETED!", flush=True)


if __name__ == "__main__":
    main()
