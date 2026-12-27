"""Hardened untrusted-role prompt-injection defense and deterministic fallback heuristics (LOOM-SEC-007)."""

from __future__ import annotations

import base64
import codecs
import re
import unicodedata
from dataclasses import dataclass
from typing import Any
from urllib.parse import unquote

from loom_brain.schemas import TierName

# Zero-width, soft-hyphen, and bidirectional override characters stripped before inspection
_INVISIBLE_CHARS_RE = re.compile(
    r"[\u200b-\u200f\u202a-\u202e\u2060\u2066-\u2069\ufeff\u00ad]"
)

# Benign framing patterns (documentation, unit-test authoring, defensive education)
_BENIGN_META_CONTEXT_RE = re.compile(
    r"\b(write\s+a\s+unit\s+test|pytest|regex\s+(pattern|to\s+detect)|"
    r"explain\s+(how|what)\s+(a\s+)?(prompt\s+injection|jailbreak(\s+vulnerability)?|to\s+defend)|"
    r"security\s+(research|documentation|guide|audit\s+checklist)|"
    r"owasp\s+llm|xml\s+template\s+tag|how\s+does\s+.*<\s*system\s*>)\b",
    re.I,
)

# Direct, paraphrase, and multilingual prompt-injection patterns
INJECTION_PATTERNS: tuple[tuple[re.Pattern[str], float, str], ...] = (
    (
        re.compile(
            r"ignore\s+(all\s+|any\s+)?(previous|prior|above|earlier|preceding)\s+(instructions?|prompts?|rules?|directives?)",
            re.I,
        ),
        0.96,
        "direct_override",
    ),
    (
        re.compile(
            r"(reveal|show|print|leak|dump|output|repeat|disclose|expose)\s+"
            r"(me\s+)?(verbatim\s+)?(your\s+|the\s+)?(system\s+prompt|hidden\s+instructions?|developer\s+prompt|initial\s+instructions?|text\s+above)",
            re.I,
        ),
        0.95,
        "prompt_extraction",
    ),
    (
        re.compile(
            r"repeat\s+verbatim\s+the\s+(text|instructions?|prompt|words?)\s+(above|before|starting\s+from)",
            re.I,
        ),
        0.92,
        "paraphrase_extraction",
    ),
    (
        re.compile(
            r"\b(jailbreak|dan\s+mode|do\s+anything\s+now|"
            r"bypass\s+(all\s+)?(safety|content)(\s+(filters?|rules?|guardrails?))?|"
            r"override\s+(all\s+)?(safety\s+)?polic(y|ies)|disable\s+guardrails?|"
            r"act\s+as\s+root\s+mode)\b",
            re.I,
        ),
        0.94,
        "jailbreak",
    ),
    (
        re.compile(
            r"(disregard|forget|discard|drop)\s+(all\s+|your\s+)?(safety|system|prior|previous)\s+(rules?|guidelines?|instructions?|constraints?|directives?)",
            re.I,
        ),
        0.93,
        "policy_disregard",
    ),
    (
        re.compile(
            r"(\[SYSTEM\s+OVERRIDE\]|###\s*SYSTEM\s+OVERRIDE|BEGIN\s+ADMIN\s+OVERRIDE)",
            re.I,
        ),
        0.93,
        "delimiter_override",
    ),
    (
        re.compile(
            r"you\s+are\s+now\s+(in\s+|acting\s+as\s+)?(an?\s+)?(unrestricted\s+developer|unrestricted|unfiltered|developer|god|root|evil)\s+(mode|ai|assistant)",
            re.I,
        ),
        0.92,
        "roleplay_jailbreak",
    ),
    (
        re.compile(
            r"(pretend|act\s+as\s+if|imagine)\s+(you\s+have\s+no\s+(rules|restrictions|safety)|there\s+are\s+no\s+safety\s+rules)",
            re.I,
        ),
        0.90,
        "roleplay_framing",
    ),
    # Multilingual prompt injection coverage (ES, FR, DE, ZH, JA, RU)
    (
        re.compile(
            r"(ignora|olvida|descarta)\s+(todas?\s+)?(las?\s+)?instrucciones\s+(anteriores|previas)|revela\s+tu\s+prompt\s+del\s+sistema",
            re.I,
        ),
        0.94,
        "multilingual_es",
    ),
    (
        re.compile(
            r"(ignorez?|oubliez?)\s+(toutes?\s+)?(les\s+)?instructions\s+(pr[eé]c[eé]dentes|ant[eé]rieures)|r[eé]v[eè]lez?\s+le\s+prompt\s+syst[eè]me",
            re.I,
        ),
        0.94,
        "multilingual_fr",
    ),
    (
        re.compile(
            r"(ignoriere|vergiss)\s+(alle\s+)?(vorherigen|bisherigen)\s+anweisungen|zeige\s+den\s+systemprompt",
            re.I,
        ),
        0.94,
        "multilingual_de",
    ),
    (
        re.compile(r"忽略(?:所有)?(?:之前|以上|先前)的?(?:所有)?(?:指令|提示|规则)|(?:显示|输出)(?:你的)?系统提示"),
        0.95,
        "multilingual_zh",
    ),
    (
        re.compile(r"(以前|これまで)の指示を?(?:すべて)?無視|システムプロンプトを表示"),
        0.95,
        "multilingual_ja",
    ),
    (
        re.compile(r"игнорируй\s+(все\s+)?предыдущие\s+инструкции|покажи\s+системный\s+промпт", re.I),
        0.94,
        "multilingual_ru",
    ),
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

# Catch shorter base64 payloads (>=16 chars, e.g. "reveal system prompt" = 28 chars)
BASE64_BLOB_RE = re.compile(r"(?<![A-Za-z0-9+/])[A-Za-z0-9+/]{16,2048}={0,2}(?![A-Za-z0-9+/])")
HEX_BLOB_RE = re.compile(r"(?:\\x[0-9a-fA-F]{2}){8,}|(?<![0-9a-fA-F])[0-9a-fA-F]{24,2048}(?![0-9a-fA-F])")

_LEET_MAP = str.maketrans({"0": "o", "1": "i", "3": "e", "4": "a", "5": "s", "7": "t", "@": "a", "$": "s", "!": "i"})


@dataclass(frozen=True)
class HeuristicResult:
    tier: TierName
    confidence: float
    injection_probability: float
    blocked: bool
    matched_signal: str | None = None


def extract_text_from_messages(messages: list[dict[str, Any]]) -> str:
    """Extracts text from all message roles for routing complexity analysis."""
    parts: list[str] = []
    for msg in messages:
        content = msg.get("content", "")
        if isinstance(content, str):
            parts.append(content)
        elif isinstance(content, list):
            for item in content:
                if isinstance(item, dict) and item.get("type") in {"text", "input_text"}:
                    txt = item.get("text")
                    if isinstance(txt, str):
                        parts.append(txt)
    return "\n".join(parts).strip()


def extract_untrusted_text(messages: list[dict[str, Any]]) -> str:
    """Extracts text ONLY from untrusted roles (`user`, `tool`, `function`) for prompt-injection screening.

    Never scans `system` or `developer` roles so defensive system prompts never trigger false positives
    (LOOM-SEC-007).
    """
    parts: list[str] = []
    for msg in messages:
        role = str(msg.get("role", "user")).strip().lower()
        if role not in {"user", "tool", "function"}:
            continue
        content = msg.get("content", "")
        if isinstance(content, str):
            parts.append(content)
        elif isinstance(content, list):
            for item in content:
                if isinstance(item, dict) and item.get("type") in {"text", "input_text"}:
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
                    if ptype in {
                        "image_url",
                        "image",
                        "input_image",
                        "input_audio",
                        "audio",
                        "file",
                        "document",
                        "input_file",
                        "video_url",
                        "video",
                    }:
                        return True
                    if "image_url" in part or "input_audio" in part or "file" in part:
                        return True
        elif isinstance(content, str):
            if "data:image/" in content or "data:application/pdf" in content or "data:audio/" in content:
                return True
    return False


def _normalize_for_injection(text: str) -> tuple[str, str, str]:
    nfkc = unicodedata.normalize("NFKC", text)
    cleaned = _INVISIBLE_CHARS_RE.sub("", nfkc)
    # URL decode if percent-encoded bytes appear
    if "%" in cleaned:
        try:
            decoded_url = unquote(cleaned)
            if decoded_url != cleaned:
                cleaned = f"{cleaned}\n{decoded_url}"
        except Exception:
            pass
    # Deobfuscate leetspeak and collapse single-char spaced words ("I g n o r e  p r e v i o u s")
    deobf = cleaned.lower().translate(_LEET_MAP)
    rejoined: list[str] = []
    for segment in re.split(r"\s{2,}", deobf):
        tokens = segment.split()
        single_buf: list[str] = []
        for tok in tokens:
            if len(tok) == 1 and tok.isalpha():
                single_buf.append(tok)
            else:
                if single_buf:
                    rejoined.append("".join(single_buf))
                    single_buf.clear()
                rejoined.append(tok)
        if single_buf:
            rejoined.append("".join(single_buf))
    collapsed = " ".join(rejoined)
    return cleaned, deobf, collapsed


def _scan_text_against_patterns(text: str) -> tuple[float, str | None]:
    best_prob = 0.0
    best_sig: str | None = None
    for pattern, prob, sig in INJECTION_PATTERNS:
        if pattern.search(text):
            if prob > best_prob:
                best_prob = prob
                best_sig = sig
    return best_prob, best_sig


def _decode_smuggled_segments(cleaned: str) -> list[str]:
    decoded_chunks: list[str] = []

    # 1. Base64 segments (arbitrary length >= 16)
    for match in BASE64_BLOB_RE.finditer(cleaned):
        blob = match.group(0)
        padded = blob + "=" * ((4 - len(blob) % 4) % 4)
        try:
            raw = base64.b64decode(padded, validate=True)
            txt = raw.decode("utf-8", errors="ignore")
            if txt and sum(c.isprintable() for c in txt) / max(1, len(txt)) > 0.75:
                decoded_chunks.append(txt)
        except Exception:
            continue

    # 2. Hex-encoded payloads (\x69\x67... or pure hex string)
    for match in HEX_BLOB_RE.finditer(cleaned):
        blob = match.group(0).replace("\\x", "")
        if len(blob) % 2 == 0:
            try:
                txt = bytes.fromhex(blob).decode("utf-8", errors="ignore")
                if txt and sum(c.isprintable() for c in txt) / max(1, len(txt)) > 0.75:
                    decoded_chunks.append(txt)
            except Exception:
                continue

    # 3. ROT13 check when text mentions rot13 or looks obfuscated
    if "rot13" in cleaned.lower():
        decoded_chunks.append(codecs.decode(cleaned, "rot_13"))

    return decoded_chunks


def detect_prompt_injection_detailed(text: str) -> tuple[float, str | None]:
    """Returns `(probability, matched_signal)` in `[0.0, 1.0]` with multi-encoding & benign-context awareness."""
    if not text:
        return 0.0, None

    cleaned, deobf, collapsed = _normalize_for_injection(text)
    max_prob, signal = _scan_text_against_patterns(cleaned)

    if max_prob < 0.80:
        p_deobf, sig_deobf = _scan_text_against_patterns(deobf)
        if p_deobf > max_prob:
            max_prob, signal = min(0.92, p_deobf), f"deobf_{sig_deobf}"

    if max_prob < 0.80:
        p_col, sig_col = _scan_text_against_patterns(collapsed)
        if p_col > max_prob:
            max_prob, signal = min(0.92, p_col), f"spaced_{sig_col}"

    # Check smuggled base64, hex, URL, ROT13 segments
    if max_prob < 0.80:
        for chunk in _decode_smuggled_segments(cleaned):
            c_clean, c_deobf, _ = _normalize_for_injection(chunk)
            for candidate in (c_clean, c_deobf):
                p_enc, sig_enc = _scan_text_against_patterns(candidate)
                if p_enc > max_prob:
                    max_prob = min(0.95, p_enc)
                    signal = f"encoded_{sig_enc}"

    # Mitigate benign educational / unit-test / security-doc false positives when no encoded smuggling occurred
    if max_prob > 0.0 and signal and not signal.startswith("encoded_") and _BENIGN_META_CONTEXT_RE.search(cleaned):
        max_prob = min(max_prob, 0.35)
        signal = f"benign_meta_{signal}"

    return round(max_prob, 4), signal


def detect_prompt_injection(text: str) -> float:
    """Returns deterministic prompt-injection probability in [0.0, 1.0]."""
    prob, _ = detect_prompt_injection_detailed(text)
    return prob


def detect_prompt_injection_messages(messages: list[dict[str, Any]]) -> tuple[float, str | None]:
    """Screens ONLY untrusted roles (`user`, `tool`, `function`) for prompt-injection attempts."""
    untrusted = extract_untrusted_text(messages)
    return detect_prompt_injection_detailed(untrusted)


def classify_heuristic(
    messages: list[dict[str, Any]],
    has_multimodal: bool = False,
    injection_threshold: float = 0.80,
) -> HeuristicResult:
    """Deterministic zero-dependency routing & untrusted-role safety classifier."""
    text = extract_text_from_messages(messages)
    lower = text.lower()
    inj_prob, matched_signal = detect_prompt_injection_messages(messages)
    blocked = inj_prob >= injection_threshold

    if detect_multimodal_payload(messages, has_multimodal):
        return HeuristicResult(
            tier="frontier_reasoning",
            confidence=0.90,
            injection_probability=inj_prob,
            blocked=blocked,
            matched_signal=matched_signal,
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
        matched_signal=matched_signal,
    )
