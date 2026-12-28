"""Hatchling build hook packaging `python/loom_sdk` cleanly for both sdist and wheel builds."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from hatchling.builders.hooks.plugin.interface import BuildHookInterface


class CustomBuildHook(BuildHookInterface):
    def initialize(self, version: str, build_data: dict[str, Any]) -> None:
        root = Path(self.root)
        local_pkg = root / "loom_sdk"
        monorepo_pkg = (root / ".." / "python" / "loom_sdk").resolve()
        src = local_pkg if local_pkg.is_dir() else monorepo_pkg
        if not src.is_dir():
            raise FileNotFoundError(f"loom_sdk source directory not found at {local_pkg} or {monorepo_pkg}")

        force_include = build_data.setdefault("force_include", {})
        for py_file in sorted(src.rglob("*.py")):
            rel = py_file.relative_to(src).as_posix()
            force_include[str(py_file)] = f"loom_sdk/{rel}"
