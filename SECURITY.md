# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.2.x` (`main`) | Yes |
| `< 0.2.0` | No — upgrade to `0.2.x` for mandatory auth, SSRF protection, and multi-tenant cache isolation |

## Reporting a Vulnerability

**Please do not report security vulnerabilities via public GitHub issues.**

Instead, report vulnerabilities privately via GitHub Security Advisories (`Security -> Advisories -> Report a vulnerability`) or by emailing the repository maintainers directly. Include:

- Affected component (`loom-proxy`, `loom_brain`, `loom_sdk`, `frontend`, or `deploy/`).
- Reproduction steps or proof-of-concept request/config.
- Impact assessment (auth bypass, SSRF, cross-tenant cache leak, secret leakage, DoS).

We acknowledge reports within **48 hours** and aim to release a patched version with regression tests within **7 days** for critical/high issues.

## Security Hardening Defaults for Production

When deploying Loom outside local development, ALWAYS enable:

- `LOOM_AUTH_MODE=required` with hashed virtual API keys (`LOOM_API_KEYS` / `LOOM_API_KEYS_FILE`)
- `LOOM_SSRF_STRICT=true`
- `LOOM_ALLOW_TEST_HOOKS=false`
- `LOOM_HIDE_CACHE_HEADERS=true`
- `LOOM_EGRESS_REDACTION=true` (when handling regulated PII/secrets)
- `LOOM_INTERNAL_AUTH_TOKEN=<random-256-bit-secret>` between `loom-proxy` and `loom_brain`
- `degraded_security_mode: balanced_prod` or `strict_regulated` in `configs/routing_policy.yaml`
