"""Opt-in Guardrailed Semantic Caching (`LOOM-CACHE-008`).

Semantic caching is DISABLED by default (`enabled=False`) because naive embedding caches
silently return wrong answers on prompts differing only by a number, date, code symbol,
or personal context. This module enforces strict deterministic bypass guards BEFORE
vector similarity lookup:
- Blocks prompts containing numbers/dates/currency/UUIDs/URLs
- Blocks code snippets/fences/operators
- Blocks temporal or personal-context tokens (`today`, `now`, `yesterday`, `my`, `our`)
- Blocks stochastic requests (`temperature > 0.2`) or tool-calling/structured schemas
- Strictly isolates entries per `tenant_id` and `policy_epoch`
"""

from __future__ import annotations

import hashlib
import re
import time
from dataclasses import dataclass, field
from typing import Any

import numpy as np

_NUM_OR_DATE_RE = re.compile(r"\d")
_CODE_SIGNAL_RE = re.compile(
    r"(```|def\s+\w+|class\s+\w+|fn\s+\w+|function\s+\w+|SELECT\s+|INSERT\s+|=>|==|!=|\{|\}|\[|\])",
    re.IGNORECASE,
)
_TEMPORAL_OR_PERSONAL_RE = re.compile(
    r"\b(today|tomorrow|yesterday|now|currently|latest|recent|my|mine|our|ours|this\s+week|this\s+year)\b",
    re.IGNORECASE,
)
_URL_OR_EMAIL_RE = re.compile(r"(https?://|\b[\w.+-]+@[\w-]+\.[\w.-]+\b)", re.IGNORECASE)
_TOKEN_RE = re.compile(r"[a-z0-9']+")


@dataclass(frozen=True)
class GuardrailDecision:
    eligible: bool
    bypass_reason: str | None = None


@dataclass
class SemanticCacheEntry:
    tenant_id: str
    policy_epoch: str
    prompt: str
    embedding: np.ndarray
    response: dict[str, Any]
    created_at: float
    ttl_seconds: float


@dataclass
class SemanticCacheStats:
    lookups: int = 0
    hits: int = 0
    misses: int = 0
    guardrail_bypasses: int = 0
    bypass_reasons: dict[str, int] = field(default_factory=dict)


def check_semantic_cache_guardrails(
    prompt: str,
    *,
    temperature: float | None = 0.0,
    has_tools: bool = False,
    has_response_format: bool = False,
) -> GuardrailDecision:
    """Returns whether a prompt is safe for approximate semantic matching."""
    text = prompt.strip()
    if len(text) < 12 or len(text) > 1200:
        return GuardrailDecision(False, "length_out_of_bounds")
    if temperature is not None and temperature > 0.2:
        return GuardrailDecision(False, "stochastic_temperature")
    if has_tools or has_response_format:
        return GuardrailDecision(False, "structured_or_tool_request")
    if _NUM_OR_DATE_RE.search(text):
        return GuardrailDecision(False, "contains_numbers_or_dates")
    if _CODE_SIGNAL_RE.search(text):
        return GuardrailDecision(False, "contains_code_syntax")
    if _URL_OR_EMAIL_RE.search(text):
        return GuardrailDecision(False, "contains_url_or_email")
    if _TEMPORAL_OR_PERSONAL_RE.search(text):
        return GuardrailDecision(False, "temporal_or_personal_context")
    return GuardrailDecision(True, None)


def embed_text_hashed(text: str, dim: int = 512) -> np.ndarray:
    """Deterministic sub-millisecond L2-normalized word + char 3-gram hashed embedding."""
    vec = np.zeros(dim, dtype=np.float32)
    lower = " ".join(text.lower().split())
    words = _TOKEN_RE.findall(lower)
    for w in words:
        h = int.from_bytes(hashlib.blake2b(f"w:{w}".encode(), digest_size=4).digest(), "little")
        sign = 1.0 if (h & 1) == 0 else -1.0
        vec[(h >> 1) % dim] += 2.0 * sign
    for i in range(len(words) - 1):
        bg = f"b:{words[i]}_{words[i + 1]}"
        h = int.from_bytes(hashlib.blake2b(bg.encode(), digest_size=4).digest(), "little")
        sign = 1.0 if (h & 1) == 0 else -1.0
        vec[(h >> 1) % dim] += 1.5 * sign
    for i in range(max(0, len(lower) - 2)):
        cg = f"c:{lower[i : i + 3]}"
        h = int.from_bytes(hashlib.blake2b(cg.encode(), digest_size=4).digest(), "little")
        sign = 1.0 if (h & 1) == 0 else -1.0
        vec[(h >> 1) % dim] += 0.4 * sign
    norm = float(np.linalg.norm(vec))
    if norm > 1e-8:
        vec /= norm
    return vec


class GuardrailedSemanticCache:
    """Opt-in tenant-isolated approximate semantic cache with strict safety bypass guards."""

    def __init__(
        self,
        *,
        enabled: bool = False,
        similarity_threshold: float = 0.90,
        max_entries: int = 2048,
        ttl_seconds: float = 300.0,
        dim: int = 512,
    ) -> None:
        self.enabled = enabled
        self.similarity_threshold = similarity_threshold
        self.max_entries = max_entries
        self.ttl_seconds = ttl_seconds
        self.dim = dim
        self._entries: list[SemanticCacheEntry] = []
        self.stats = SemanticCacheStats()

    def lookup(
        self,
        prompt: str,
        *,
        tenant_id: str,
        policy_epoch: str = "1",
        temperature: float | None = 0.0,
        has_tools: bool = False,
        has_response_format: bool = False,
    ) -> tuple[dict[str, Any] | None, float, str | None]:
        if not self.enabled:
            return None, 0.0, "disabled"
        self.stats.lookups += 1
        guard = check_semantic_cache_guardrails(
            prompt,
            temperature=temperature,
            has_tools=has_tools,
            has_response_format=has_response_format,
        )
        if not guard.eligible:
            self.stats.guardrail_bypasses += 1
            reason = guard.bypass_reason or "guardrail"
            self.stats.bypass_reasons[reason] = self.stats.bypass_reasons.get(reason, 0) + 1
            return None, 0.0, reason

        now = time.monotonic()
        query_emb = embed_text_hashed(prompt, dim=self.dim)
        best_score = 0.0
        best_entry: SemanticCacheEntry | None = None

        alive: list[SemanticCacheEntry] = []
        for entry in self._entries:
            if now - entry.created_at > entry.ttl_seconds:
                continue
            alive.append(entry)
            if entry.tenant_id != tenant_id or entry.policy_epoch != policy_epoch:
                continue
            sim = float(np.dot(query_emb, entry.embedding))
            if sim > best_score:
                best_score = sim
                best_entry = entry
        self._entries = alive

        if best_entry is not None and best_score >= self.similarity_threshold:
            self.stats.hits += 1
            return best_entry.response, round(best_score, 4), None

        self.stats.misses += 1
        return None, round(best_score, 4), None

    def put(
        self,
        prompt: str,
        response: dict[str, Any],
        *,
        tenant_id: str,
        policy_epoch: str = "1",
        temperature: float | None = 0.0,
        has_tools: bool = False,
        has_response_format: bool = False,
    ) -> bool:
        if not self.enabled:
            return False
        guard = check_semantic_cache_guardrails(
            prompt,
            temperature=temperature,
            has_tools=has_tools,
            has_response_format=has_response_format,
        )
        if not guard.eligible:
            return False
        if len(self._entries) >= self.max_entries:
            self._entries.pop(0)
        self._entries.append(
            SemanticCacheEntry(
                tenant_id=tenant_id,
                policy_epoch=policy_epoch,
                prompt=prompt,
                embedding=embed_text_hashed(prompt, dim=self.dim),
                response=response,
                created_at=time.monotonic(),
                ttl_seconds=self.ttl_seconds,
            )
        )
        return True
