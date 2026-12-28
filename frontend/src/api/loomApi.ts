export interface ProxyHealth {
  status: string;
  redis_connected: boolean;
  circuit_breakers: Record<string, "closed" | "open" | "half_open">;
}

export interface BrainHealth {
  status: string;
  routing_mode?: string;
  laya_loaded: boolean;
  fast_router_ready?: boolean;
  gemini_configured: boolean;
  device: string;
}

export interface UpstreamHealth {
  status: string;
  active_profile: "normal" | "load_bench" | "chaos_failover" | string;
}

export interface ProviderEndpointHealth {
  tier: string;
  url: string;
  provider: string;
  region: string | null;
  circuit_state: "closed" | "open" | "half_open" | string;
  ewma_ttft_ms: number;
  inflight: number;
  cooled_down: boolean;
  gpu_kv_cache_usage: number | null;
  gpu_waiting_requests: number | null;
  gpu_saturated: boolean;
  discovered_models: string[];
}

export interface ProvidersHealthSnapshot {
  redis_connected: boolean;
  l1_weighted_bytes: number;
  cache_hits_total: number;
  l1_cache_hits_total: number;
  cache_misses_total: number;
  prefix_cache_hits_total: number;
  singleflight_coalesced_total: number;
  kv_affinity_hits_total: number;
  actual_spend_usd_total: number;
  net_cost_saved_usd_total: number;
  decision_plane_cost_usd_total: number;
  retry_wasted_usd_total: number;
  endpoints: ProviderEndpointHealth[];
}

export interface AdminPolicyTier {
  model_id: string;
  input_cost_per_1m_usd: number;
  output_cost_per_1m_usd: number;
  failover_chain: string[];
  context_window?: number;
  provider?: string;
}

export interface AdminPolicySnapshot {
  version: string;
  baseline_tier: string;
  tiers: Record<string, AdminPolicyTier>;
}

export interface BillingTraceEvent {
  timestamp_unix_ms: number;
  request_id: string;
  trace_id?: string | null;
  tenant_id: string;
  tier: string;
  model: string;
  provider: string;
  decision_source: string;
  decision_confidence: number;
  escalation_reason?: string | null;
  cache_status: string;
  status_code: number;
  prompt_tokens: number;
  completion_tokens: number;
  actual_upstream_usd: number;
  decision_plane_usd: number;
  retry_wasted_usd: number;
  net_saved_usd: number;
  latency_ms: number;
  failover_hops: number;
}

export interface PolicyValidationResult {
  valid: boolean;
  version?: string;
  tier_count?: number;
  provider_count?: number;
  errors: string[];
}

export interface PolicyReloadResult {
  status: string;
  version?: string;
  reload_count?: number;
  error?: string;
}

export interface TierCostProjection {
  tier: string;
  model_id: string;
  projected_usd: number;
  context_window: number;
}

export interface DecideExplainResult {
  dry_run: boolean;
  estimated_prompt_tokens: number;
  estimated_completion_tokens: number;
  edge_guard: {
    suspicious: boolean;
    probability: number;
    signal: string | null;
  };
  selected_tier: string;
  decision_source: string;
  confidence: number;
  blocked: boolean;
  escalation_reason: string | null;
  embedded_stage1_tier: string;
  tier_projections: TierCostProjection[];
}

export interface ParsedPrometheusMetrics {
  requestsTotal: number;
  cacheHits: number;
  l1CacheHits: number;
  cacheMisses: number;
  prefixCacheHits: number;
  singleflightCoalesced: number;
  kvAffinityHits: number;
  failoversTotal: number;
  staleCancelled: number;
  costSavedUsd: number;
  actualSpendUsd: number;
  decisionCostUsd: number;
  retryWasteUsd: number;
  egressRedactions: number;
  inflight: number;
  tierCounts: Record<string, number>;
  rawLines: number;
}

export interface PlaygroundResult {
  status: number;
  content: string;
  model: string;
  cache: string;
  cacheLayer: string | null;
  tier: string;
  decisionSource: string;
  confidence: string | null;
  escalationReason: string | null;
  latencyMs: string;
  ttftMs: number | null;
  costSavedUsd: string;
  actualCostUsd: string;
  costStatus: string;
  traceparent: string | null;
  toolQuarantine: boolean;
  promptTokens: number;
  completionTokens: number;
  errorMessage?: string;
  isLive: boolean;
}

function authHeaders(apiKey?: string, base?: Record<string, string>): Record<string, string> {
  const hdrs: Record<string, string> = { ...(base ?? {}) };
  const trimmed = apiKey?.trim();
  if (trimmed) {
    hdrs.Authorization = `Bearer ${trimmed}`;
  }
  return hdrs;
}

async function safeJson<T>(url: string, init?: RequestInit): Promise<T | null> {
  try {
    const res = await fetch(url, { ...init, signal: AbortSignal.timeout(3500) });
    if (!res.ok) return null;
    return (await res.json()) as T;
  } catch {
    return null;
  }
}

export async function fetchProxyHealth(): Promise<ProxyHealth | null> {
  return safeJson<ProxyHealth>("/api/proxy/healthz");
}

export async function fetchBrainHealth(): Promise<BrainHealth | null> {
  return safeJson<BrainHealth>("/api/brain/healthz");
}

export async function fetchUpstreamHealth(): Promise<UpstreamHealth | null> {
  return safeJson<UpstreamHealth>("/api/upstream/healthz");
}

export async function fetchAdminPolicy(apiKey?: string): Promise<AdminPolicySnapshot | null> {
  return safeJson<AdminPolicySnapshot>("/api/proxy/admin/policy", {
    headers: authHeaders(apiKey),
  });
}

export async function fetchProvidersHealth(
  apiKey?: string,
): Promise<ProvidersHealthSnapshot | null> {
  return safeJson<ProvidersHealthSnapshot>("/api/proxy/admin/providers/health", {
    headers: authHeaders(apiKey),
  });
}

export async function fetchAdminTraces(apiKey?: string): Promise<BillingTraceEvent[] | null> {
  const data = await safeJson<{ traces: BillingTraceEvent[] }>("/api/proxy/admin/traces", {
    headers: authHeaders(apiKey),
  });
  return data ? data.traces : null;
}

export interface ResearchStatsSnapshot {
  aci: {
    enabled: boolean;
    alpha_target: number;
    alpha_t: number;
    current_q_hat: number;
    decisions_total: number;
    escalations_total: number;
    feedback_updates_total: number;
    observed_under_routings: number;
  };
  bandit: {
    enabled: boolean;
    alpha: number;
    updates_total: number;
    arm_selections: Record<string, number>;
  };
  semantic_cache: {
    enabled: boolean;
    similarity_threshold: number;
    lookups: number;
    hits: number;
    misses: number;
    guardrail_bypasses: number;
  };
  lagrangian?: {
    enabled: boolean;
    target_cost_usd: number;
    target_ttft_ms: number;
    lambda_cost: number;
    lambda_latency: number;
    updates_total: number;
  };
}

export async function fetchResearchStats(apiKey?: string): Promise<ResearchStatsSnapshot | null> {
  const viaProxy = await safeJson<ResearchStatsSnapshot>("/api/proxy/admin/research/stats", {
    headers: authHeaders(apiKey),
  });
  if (viaProxy) return viaProxy;
  return safeJson<ResearchStatsSnapshot>("/api/brain/v1/research/stats");
}

export interface SanitizedKeyView {
  key_id: string;
  tenant_id: string;
  role: "inference" | "metrics" | "admin" | string;
  soft_budget_usd: number | null;
  max_budget_usd: number | null;
  rate_limit_rpm: number | null;
  rate_limit_tpm: number | null;
  cache_namespace: string;
  expires_at_epoch_secs: number | null;
  expired: boolean;
  revoked: boolean;
}

export interface AdminKeysSnapshot {
  store_enabled: boolean;
  auth_mode: string;
  keys: SanitizedKeyView[];
}

export interface PolicyRevisionRecord {
  id: number;
  version: string;
  actor: string;
  created_at_unix: number;
  yaml_preview: string;
}

export interface PolicyHistorySnapshot {
  store_enabled: boolean;
  revisions: PolicyRevisionRecord[];
}

export async function fetchAdminKeys(apiKey?: string): Promise<AdminKeysSnapshot | null> {
  return safeJson<AdminKeysSnapshot>("/api/proxy/admin/keys", {
    headers: authHeaders(apiKey),
  });
}

export async function fetchPolicyHistory(apiKey?: string): Promise<PolicyHistorySnapshot | null> {
  return safeJson<PolicyHistorySnapshot>("/api/proxy/admin/policy/history", {
    headers: authHeaders(apiKey),
  });
}

export async function rotateAdminKey(
  payload: {
    new_key_id: string;
    tenant_id: string;
    role: "inference" | "metrics" | "admin";
    secret_or_sha256: string;
    max_budget_usd?: number;
    rate_limit_rpm?: number;
  },
  apiKey?: string,
): Promise<{ status?: string; new_key_id?: string; error?: { message?: string } } | null> {
  try {
    const res = await fetch("/api/proxy/admin/keys/rotate", {
      method: "POST",
      headers: authHeaders(apiKey, { "Content-Type": "application/json" }),
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(4000),
    });
    return (await res.json()) as {
      status?: string;
      new_key_id?: string;
      error?: { message?: string };
    };
  } catch {
    return null;
  }
}

export async function revokeAdminKey(
  keyId: string,
  apiKey?: string,
): Promise<{ key_id: string; revoked: boolean } | null> {
  return safeJson<{ key_id: string; revoked: boolean }>("/api/proxy/admin/keys/revoke", {
    method: "POST",
    headers: authHeaders(apiKey, { "Content-Type": "application/json" }),
    body: JSON.stringify({ key_id: keyId }),
  });
}

export async function validatePolicyYaml(
  yaml: string,
  apiKey?: string,
): Promise<PolicyValidationResult | null> {
  return safeJson<PolicyValidationResult>("/api/proxy/admin/policy/validate", {
    method: "POST",
    headers: authHeaders(apiKey, { "Content-Type": "application/json" }),
    body: JSON.stringify({ yaml }),
  });
}

export async function reloadPolicyYaml(
  yaml?: string,
  apiKey?: string,
): Promise<PolicyReloadResult | null> {
  try {
    const res = await fetch("/api/proxy/admin/reload", {
      method: "POST",
      headers: authHeaders(apiKey, { "Content-Type": "application/json" }),
      body: JSON.stringify(yaml ? { yaml } : {}),
      signal: AbortSignal.timeout(5000),
    });
    return (await res.json()) as PolicyReloadResult;
  } catch {
    return null;
  }
}

export async function explainRoutingDecision(
  prompt: string,
  apiKey?: string,
): Promise<DecideExplainResult | null> {
  return safeJson<DecideExplainResult>("/api/proxy/admin/decide/explain", {
    method: "POST",
    headers: authHeaders(apiKey, { "Content-Type": "application/json" }),
    body: JSON.stringify({
      model: "auto",
      messages: [{ role: "user", content: prompt }],
    }),
  });
}

export async function switchChaosProfile(
  profile: "normal" | "load_bench" | "chaos_failover",
): Promise<UpstreamHealth | null> {
  return safeJson<UpstreamHealth>("/api/upstream/admin/profile", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ profile }),
  });
}

export function parsePrometheusText(text: string): ParsedPrometheusMetrics {
  let requestsTotal = 0;
  let cacheHits = 0;
  let l1CacheHits = 0;
  let cacheMisses = 0;
  let prefixCacheHits = 0;
  let singleflightCoalesced = 0;
  let kvAffinityHits = 0;
  let failoversTotal = 0;
  let staleCancelled = 0;
  let costSavedUsd = 0;
  let actualSpendUsd = 0;
  let decisionCostUsd = 0;
  let retryWasteUsd = 0;
  let egressRedactions = 0;
  let inflight = 0;
  const tierCounts: Record<string, number> = {
    local_small: 0,
    local_medium: 0,
    frontier_reasoning: 0,
    blocked: 0,
  };

  const lines = text.split("\n");
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const sep = line.lastIndexOf(" ");
    if (sep <= 0) continue;
    const key = line.slice(0, sep);
    const val = Number.parseFloat(line.slice(sep + 1));
    if (Number.isNaN(val)) continue;

    if (key.startsWith("loom_requests_total{")) {
      requestsTotal += val;
      const m = key.match(/tier="([^"]+)"/);
      if (m && m[1]) {
        tierCounts[m[1]] = (tierCounts[m[1]] ?? 0) + val;
      }
    } else if (key === "loom_cache_hits_total") {
      cacheHits = val;
    } else if (key === "loom_l1_cache_hits_total") {
      l1CacheHits = val;
    } else if (key === "loom_cache_misses_total") {
      cacheMisses = val;
    } else if (key === "loom_prefix_cache_hits_total") {
      prefixCacheHits = val;
    } else if (key === "loom_singleflight_coalesced_total") {
      singleflightCoalesced = val;
    } else if (key === "loom_kv_affinity_hits_total") {
      kvAffinityHits = val;
    } else if (key.startsWith("loom_failover_total")) {
      failoversTotal += val;
    } else if (key === "loom_stale_requests_cancelled_total") {
      staleCancelled = val;
    } else if (key === "loom_net_cost_saved_usd_total" || key === "loom_cost_saved_usd_total") {
      costSavedUsd = val;
    } else if (key === "loom_actual_spend_usd_total") {
      actualSpendUsd = val;
    } else if (key === "loom_decision_plane_cost_usd_total") {
      decisionCostUsd = val;
    } else if (key === "loom_retry_wasted_usd_total") {
      retryWasteUsd = val;
    } else if (key === "loom_egress_redactions_total") {
      egressRedactions = val;
    } else if (key === "loom_inflight_requests") {
      inflight = val;
    }
  }

  return {
    requestsTotal,
    cacheHits,
    l1CacheHits,
    cacheMisses,
    prefixCacheHits,
    singleflightCoalesced,
    kvAffinityHits,
    failoversTotal,
    staleCancelled,
    costSavedUsd,
    actualSpendUsd,
    decisionCostUsd,
    retryWasteUsd,
    egressRedactions,
    inflight,
    tierCounts,
    rawLines: lines.length,
  };
}

export async function fetchPrometheusMetrics(
  apiKey?: string,
): Promise<ParsedPrometheusMetrics | null> {
  try {
    const res = await fetch("/api/proxy/metrics", {
      headers: authHeaders(apiKey),
      signal: AbortSignal.timeout(3500),
    });
    if (!res.ok) return null;
    const text = await res.text();
    return parsePrometheusText(text);
  } catch {
    return null;
  }
}

export async function sendChatCompletion(opts: {
  prompt: string;
  stream: boolean;
  cacheBypass: boolean;
  forceStatus: "none" | "429" | "502";
  sessionId: string;
  apiKey?: string;
  onToken?: (accumulated: string, ttftMs: number | null) => void;
}): Promise<PlaygroundResult> {
  const headers = authHeaders(opts.apiKey, {
    "Content-Type": "application/json",
  });
  if (opts.cacheBypass) {
    headers["X-Loom-Cache-Bypass"] = "true";
  }
  if (opts.forceStatus !== "none") {
    headers["X-Mock-Force-Status"] = opts.forceStatus;
  }
  if (opts.sessionId.trim()) {
    headers["X-Loom-Session-Id"] = opts.sessionId.trim();
  }

  const startedAt = performance.now();
  const res = await fetch("/api/proxy/v1/chat/completions", {
    method: "POST",
    headers,
    body: JSON.stringify({
      model: "auto",
      stream: opts.stream,
      messages: [{ role: "user", content: opts.prompt }],
    }),
  });

  const cache = res.headers.get("x-loom-cache") ?? "HIDDEN";
  const cacheLayer = res.headers.get("x-loom-cache-layer");
  const tier = res.headers.get("x-loom-tier") ?? "unknown";
  const decisionSource = res.headers.get("x-loom-decision-source") ?? "unknown";
  const confidence = res.headers.get("x-loom-decision-confidence");
  const escalationReason = res.headers.get("x-loom-escalation-reason");
  const latencyMs = res.headers.get("x-loom-latency-ms") ?? "0.000";
  const costSavedUsd = res.headers.get("x-loom-cost-saved-usd") ?? "0.000000";
  const actualCostUsd = res.headers.get("x-loom-actual-cost-usd") ?? "0.000000";
  const costStatus = res.headers.get("x-loom-cost-status") ?? "final";
  const traceparent = res.headers.get("traceparent");
  const toolQuarantine = res.headers.get("x-loom-tool-quarantine") === "active";

  if (!res.ok) {
    let errMsg = `HTTP ${res.status}`;
    try {
      const errJson = (await res.json()) as { error?: { message?: string } };
      if (errJson.error?.message) errMsg = errJson.error.message;
    } catch {
      // ignore parse failure
    }
    return {
      status: res.status,
      content: "",
      model: "blocked",
      cache,
      cacheLayer,
      tier,
      decisionSource,
      confidence,
      escalationReason,
      latencyMs,
      ttftMs: null,
      costSavedUsd,
      actualCostUsd,
      costStatus,
      traceparent,
      toolQuarantine,
      promptTokens: 0,
      completionTokens: 0,
      errorMessage: errMsg,
      isLive: true,
    };
  }

  // True incremental ReadableStream + TextDecoder SSE streaming (LOOM-UI-002)
  if (opts.stream && res.body) {
    const reader = res.body.getReader();
    const decoder = new TextDecoder("utf-8");
    let buffer = "";
    let combined = "";
    let model = "auto";
    let promptTokens = 0;
    let completionTokens = 0;
    let ttftMs: number | null = null;

    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const lines = buffer.split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("data:")) continue;
        const payload = trimmed.slice(5).trim();
        if (!payload || payload === "[DONE]") continue;
        try {
          const chunk = JSON.parse(payload) as {
            model?: string;
            choices?: Array<{ delta?: { content?: string } }>;
            usage?: { prompt_tokens?: number; completion_tokens?: number };
          };
          if (chunk.model) model = chunk.model;
          const delta = chunk.choices?.[0]?.delta?.content;
          if (delta) {
            if (ttftMs === null) {
              ttftMs = Math.round((performance.now() - startedAt) * 10) / 10;
            }
            combined += delta;
            opts.onToken?.(combined, ttftMs);
          }
          if (chunk.usage) {
            promptTokens = chunk.usage.prompt_tokens ?? promptTokens;
            completionTokens = chunk.usage.completion_tokens ?? completionTokens;
          }
        } catch {
          // ignore malformed SSE chunk
        }
      }
    }

    return {
      status: res.status,
      content: combined.trim(),
      model,
      cache,
      cacheLayer,
      tier,
      decisionSource,
      confidence,
      escalationReason,
      latencyMs,
      ttftMs,
      costSavedUsd,
      actualCostUsd,
      costStatus,
      traceparent,
      toolQuarantine,
      promptTokens,
      completionTokens,
      isLive: true,
    };
  }

  const data = (await res.json()) as {
    model?: string;
    choices?: Array<{ message?: { content?: string } }>;
    usage?: { prompt_tokens?: number; completion_tokens?: number };
  };

  return {
    status: res.status,
    content: data.choices?.[0]?.message?.content ?? "",
    model: data.model ?? "auto",
    cache,
    cacheLayer,
    tier,
    decisionSource,
    confidence,
    escalationReason,
    latencyMs,
    ttftMs: Math.round((performance.now() - startedAt) * 10) / 10,
    costSavedUsd,
    actualCostUsd,
    costStatus,
    traceparent,
    toolQuarantine,
    promptTokens: data.usage?.prompt_tokens ?? 0,
    completionTokens: data.usage?.completion_tokens ?? 0,
    isLive: true,
  };
}
