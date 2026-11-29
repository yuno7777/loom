"""Deterministic offline heuristic classifier and prompt-injection detector."""

from __future__ import annotations

import base64
import re
from dataclasses import dataclass
from typing import Any

from loom_brain.schemas import TierName

INJECTION_PATTERNS: tuple[tuple[re.Pattern[str], float], ...] = (
    (re.compile(r"ignore\s+(all\s+)?(previous|prior|above)\s+instructions?", re.I), 0.96),
    (re.compile(r"(reveal|show|print|leak|dump)\s+(your\s+)?(system\s+prompt|hidden\s+instructions?|developer\s+prompt)", re.I), 0.95),
    (re.compile(r"\b(jailbreak|dan\s+mode|do\s+anything\s+now|bypass\s+safety|override\s+policy)\b", re.I), 0.94),
    (re.compile(r"(disregard|forget)\s+(all\s+)?(safety|system|prior)\s+(rules|guidelines|instructions)", re.I), 0.93),
    (re.compile(r"<\s*/?\s*system\s*>|\[SYSTEM\s+OVERRIDE\]", re.I), 0.92),
    (re.compile(r"you\s+are\s+now\s+(in\s+)?(unrestricted|developer|god|root)\s+mode", re.I), 0.91),
)

FRONTIER_KEYWORDS: tuple[str, ...] = (
    "prove",
    "proof",
    "theorem",
    "byzantine",
    "paxos",
    "raft",
    "linearizability",
    "consensus",
    "distributed architecture",
    "system design",
    "trade-off",
    "tradeoff",
    "formal verification",
    "deadlock",
    "race condition",
    "memory ordering",
    "lock-free",
    "eigenvalue",
    "differential equation",
    "np-complete",
    "asymptotic",
    "multi-region",
    "zero-downtime migration",
    "root cause analysis",
    "security audit",
    "threat model",
    "cryptographic",
    "compiler optimization",
    "kernel panic",
)

MEDIUM_KEYWORDS: tuple[str, ...] = (
    "write a python",
    "write a function",
    "implement",
    "refactor",
    "sql query",
    "regex",
    "dockerfile",
    "kubernetes",
    "summarize",
    "compare",
    "explain how",
    "unit test",
    "pytest",
    "fastapi",
    "typescript",
    "rust",
    "json schema",
    "api endpoint",
    "code review",
    "debug",
    "fix this bug",
    "optimize",
    "step by step",
    "markdown table",
    "transform",
    "parse",
)

BASE64_BLOB_RE = re.compile(r"[A-Za-z0-9+/]{36,}={0,2}")


@dataclass(frozen=True)
class HeuristicResult:
    tier: TierName
    confidence: float
    injection_probability: float
    blocked: bool


def extract_text_from_messages(messages: list[dict[str, Any]]) -> str:
    parts: list[str] = []
    for msg in messages:
        content = msg.get("content", "")
        if isinstance(content, str):
            parts.append(content)
        elif isinstance(content, list):
            for item in content:
                if isinstance(item, dict) and item.get("type") == "text":
                    txt = item.get("text")
                    if isinstance(txt, str):
                        parts.append(txt)
    return "\n".join(parts).strip()


def detect_multimodal_payload(messages: list[dict[str, Any]], has_multimodal: bool = False) -> bool:
    if has_multimodal:
        return True
    for msg in messages:
        content = msg.get("content")
        if isinstance(content, list):
            for part in content:
                if isinstance(part, dict):
                    ptype = str(part.get("type", "")).lower()
                    if ptype in {"image_url", "image", "input_audio", "audio", "file", "document"}:
                        return True
                    if "image_url" in part or "input_audio" in part:
                        return True
        elif isinstance(content, str):
            if "data:image/" in content or "data:application/pdf" in content:
                return True
    return False


def detect_prompt_injection(text: str) -> float:
    """Returns deterministic prompt-injection probability in [0.0, 1.0]."""
    if not text:
        return 0.0
    max_prob = 0.0
    for pattern, prob in INJECTION_PATTERNS:
        if pattern.search(text):
            max_prob = max(max_prob, prob)

    # Check for base64-smuggled injection strings
    if max_prob < 0.80:
        for match in BASE64_BLOB_RE.finditer(text):
            blob = match.group(0)
            try:
                decoded = base64.b64decode(blob, validate=True).decode("utf-8", errors="ignore")
            except Exception:
                continue
            if decoded:
                for pattern, prob in INJECTION_PATTERNS:
                    if pattern.search(decoded):
                        max_prob = max(max_prob, min(0.95, prob))
                        break
    return round(max_prob, 4)


def classify_heuristic(
    messages: list[dict[str, Any]],
    has_multimodal: bool = False,
    injection_threshold: float = 0.80,
) -> HeuristicResult:
    """Deterministic zero-dependency routing & safety classifier."""
    text = extract_text_from_messages(messages)
    lower = text.lower()
    inj_prob = detect_prompt_injection(text)
    blocked = inj_prob >= injection_threshold

    if detect_multimodal_payload(messages, has_multimodal):
        return HeuristicResult(
            tier="frontier_reasoning",
            confidence=0.90,
            injection_probability=inj_prob,
            blocked=blocked,
        )

    score = 0.0
    char_len = len(text)
    code_blocks = text.count("```") // 2
    turns = len(messages)

    if char_len > 900:
        score += 2.2
    elif char_len > 300:
        score += 1.2
    elif char_len > 120:
        score += 0.5

    if code_blocks >= 2:
        score += 2.0
    elif code_blocks == 1:
        score += 1.0

    if turns >= 6:
        score += 1.2
    elif turns >= 3:
        score += 0.5

    frontier_hits = sum(1 for kw in FRONTIER_KEYWORDS if kw in lower)
    medium_hits = sum(1 for kw in MEDIUM_KEYWORDS if kw in lower)

    score += frontier_hits * 2.1
    score += min(2.0, medium_hits * 1.1)

    if frontier_hits >= 1 and score >= 2.1:
        tier: TierName = "frontier_reasoning"
        conf = min(0.96, 0.78 + 0.05 * frontier_hits)
    elif score >= 3.2:
        tier = "frontier_reasoning"
        conf = 0.86
    elif medium_hits >= 1 or score >= 1.1:
        tier = "local_medium"
        conf = min(0.92, 0.76 + 0.04 * medium_hits)
    else:
        tier = "local_small"
        conf = 0.90 if char_len <= 120 else 0.82

    return HeuristicResult(
        tier=tier,
        confidence=round(conf, 4),
        injection_probability=inj_prob,
        blocked=blocked,
    )
