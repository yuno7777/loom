## Summary

## Verification Checklist
- [ ] `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `ruff check python` and `pytest -m "not slow_download" python/tests`
- [ ] `python -m loom_eval.ci_gate`
- [ ] `(cd frontend && npm run build && npx astryx doctor)` (if console touched)
- [ ] `docker compose -f deploy/docker-compose.yml config --quiet`
- [ ] Updated `CHANGELOG.md` (if user-facing)
