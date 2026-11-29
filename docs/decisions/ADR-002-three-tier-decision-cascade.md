# ADR-002: Three-Tier Decision Cascade

## Status
Accepted

## Context
Routing every prompt with a frontier LLM is prohibitively slow and expensive, while pure regex heuristics risk under-routing nuanced reasoning prompts to weak models. Additionally, multimodal payloads (`image_url`, `input_audio`, PDFs) and adversarial prompt-injection attempts require specialized evaluation.

## Decision
Implement a 3-tier decision cascade in `loom_brain`:
1. **Tier 1 (Local Fast Path):** `convaiinnovations/laya` (421M ModernBERT-large) runs a single zero-output-token `choice` forward pass over `["local_small", "local_medium", "frontier_reasoning"]`. High-confidence predictions (`>= 0.85`) return immediately.
2. **Tier 2 (Cloud Fallback + Multimodal + Safety):** Low-confidence, multimodal, or suspected prompt-injection payloads escalate to `gemini-decision-1` (`v1beta` `decisions.create`), evaluating `routing_tier` (`choice`) and `is_prompt_injection` (`noul`) in one prefill pass. When `GEMINI_API_KEY` is unset (Zero-Key Offline Mode) or on API error, Tier 2 degrades deterministically to `heuristics.py`.
3. **Tier 3 (Safe Default):** Any total cascade error or `loom_brain` timeout defaults to `local_medium` (`decision_source: safe_default`).

## Consequences
- **Positive:** In `loom_eval` (120 prompts), `laya_local_only` achieved **0.00% under-routing** on `frontier_reasoning` prompts and **60.51%** cost savings, while the full `cascade` achieved **90.00%** routing accuracy, **100.00%** prompt-injection recall, and **75.48%** cost reduction (\$1,532.73 vs. \$6,250.00 per 1M requests).
- **Positive:** Zero-key offline mode works out of the box without paid credentials.
- **Trade-off:** On CPU-only hosts, Tier 1 ModernBERT-large adds ~502 ms p50 on cache misses (mitigated by Redis caching and GPU acceleration when CUDA is available).

## Alternatives Considered
- **Heuristics-only router:** Sub-millisecond latency (0.020 ms p50), but exhibited a **16.67%** under-routing rate on complex `frontier_reasoning` prompts.
- **Always-cloud router:** High accuracy, but fails the Zero-Key Offline Guarantee and adds external network latency to every cache miss.
