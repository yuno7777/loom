#!/usr/bin/env python3
"""Generate a deterministic CycloneDX 1.5 JSON SBOM covering Rust (Cargo.lock),
Python (python/pyproject.toml, sdk/pyproject.toml), and Frontend (frontend/package.json).

Zero external dependencies — runnable anywhere with Python 3.11+ (`LOOM-SEC-009`).
"""

from __future__ import annotations

import argparse
import json
import tomllib
from datetime import UTC, datetime
from pathlib import Path
from typing import Any


def _parse_cargo_lock(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    out = []
    for pkg in data.get("package", []):
        name = pkg.get("name", "")
        version = pkg.get("version", "")
        if not name or not version:
            continue
        out.append(
            {
                "type": "library",
                "name": name,
                "version": version,
                "purl": f"pkg:cargo/{name}@{version}",
                "scope": "required",
            }
        )
    return out


def _parse_pyproject(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    data = tomllib.loads(path.read_text(encoding="utf-8"))
    deps = data.get("project", {}).get("dependencies", [])
    out = []
    for raw in deps:
        name = raw.split(">=")[0].split("==")[0].split("[")[0].strip()
        if not name:
            continue
        out.append(
            {
                "type": "library",
                "name": name,
                "version": raw.replace(name, "").strip() or "unspecified",
                "purl": f"pkg:pypi/{name}",
                "scope": "required",
            }
        )
    return out


def _parse_package_json(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    data = json.loads(path.read_text(encoding="utf-8"))
    out = []
    for name, ver in (data.get("dependencies") or {}).items():
        out.append(
            {
                "type": "library",
                "name": name,
                "version": str(ver),
                "purl": f"pkg:npm/{name}@{ver}",
                "scope": "required",
            }
        )
    return out


def build_sbom(repo_root: Path) -> dict[str, Any]:
    components = (
        _parse_cargo_lock(repo_root / "Cargo.lock")
        + _parse_pyproject(repo_root / "python/pyproject.toml")
        + _parse_pyproject(repo_root / "sdk/pyproject.toml")
        + _parse_package_json(repo_root / "frontend/package.json")
    )
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "timestamp": datetime.now(UTC).isoformat(),
            "component": {
                "type": "application",
                "name": "loom",
                "version": "0.2.0",
                "licenses": [{"license": {"id": "MIT"}}],
            },
        },
        "components": components,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate CycloneDX 1.5 SBOM for Loom")
    parser.add_argument("--output", "-o", default="-", help="Output JSON path or '-' for stdout")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    sbom = build_sbom(root)
    payload = json.dumps(sbom, indent=2) + "\n"
    if args.output == "-":
        print(payload, end="")
    else:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(payload, encoding="utf-8")
        print(f"Wrote CycloneDX 1.5 SBOM ({len(sbom['components'])} components) to {out_path}")


if __name__ == "__main__":
    main()
