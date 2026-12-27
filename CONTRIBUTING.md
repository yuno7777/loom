# Contributing to Loom

Thank you for your interest in contributing to **Loom**! Loom is built to stay lightweight, fast, benchmark-verified, and runnable with **zero API keys or paid GPUs** out of the box.

## Engineering Principles

1. **Zero-Key Offline Reproducibility:** Every core feature and regression test must work locally with `mock-upstream` and Fast-First CPU routing without requiring paid API keys or GPUs.
2. **Honest Benchmarks:** Never compare cached mock throughput directly against uncached real-LLM throughput; always document hardware, workload, and 95% confidence intervals.
3. **Minimal, Safe Rust:** Avoid unnecessary `unsafe` blocks and keep `cargo clippy --workspace --all-targets -- -D warnings` clean.
4. **Astryx Design System Conformance:** Console changes in `frontend/` must pass `npm run build` and `npx @astryxdesign/cli@0.7.17 doctor` with 0 warnings.

## Local Verification Checklist

Before opening a pull request, run:

```bash
# 1. Rust data plane & mock upstream
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 2. Python control plane, SDK, and OOD evaluation CI gate
PYTHONPATH=python uv run --no-project --with pytest --with pytest-asyncio --with fastapi --with pydantic --with httpx --with respx --with numpy --with tabulate --with pyyaml --with ruff bash -lc '
  ruff check python &&
  pytest -m "not slow_download" python/tests &&
  python -m loom_eval.ci_gate
'

# 3. Operations Console
(cd frontend && npm run build && npx @astryxdesign/cli@0.7.17 doctor)

# 4. Docker Compose schema check
docker compose -f deploy/docker-compose.yml config --quiet
```

## Pull Request Process

- Target `main` with focused, well-tested commits.
- Update `CHANGELOG.md` under `[Unreleased]` for user-visible changes.
- Include unit or integration tests reproducing any bug fix.
