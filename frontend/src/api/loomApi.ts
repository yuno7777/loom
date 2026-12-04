export interface ProxyHealth {
  status: string;
  redis_connected: boolean;
  circuit_breakers: Record<string, "closed" | "open" | "half_open">;
}

export interface BrainHealth {
  status: string;
  laya_loaded: boolean;
  gemini_configured: boolean;
  device: string;
}

export interface UpstreamHealth {
  status: string;
  active_profile: "normal" | "load_bench" | "chaos_failover" | string;
}

export interface ParsedPrometheusMetrics {
  requestsTotal: number;
  cacheHits: number;
  cacheMisses: number;
  prefixCacheHits: number;
  failoversTotal: number;
  staleCancelled: number;
  costSavedUsd: number;
  inflight: number;
  tierCounts: Record<string, number>;
  rawLines: number;
}

export interface PlaygroundResult {
  status: number;
  content: string;
  model: string;
  cache: string;
  tier: string;
  decisionSource: string;
  latencyMs: string;
  costSavedUsd: string;
  promptTokens: number;
  completionTokens: number;
  errorMessage?: string;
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
  let cacheMisses = 0;
  let prefixCacheHits = 0;
  let failoversTotal = 0;
  let staleCancelled = 0;
  let costSavedUsd = 0;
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
    } else if (key === "loom_cache_misses_total") {
      cacheMisses = val;
    } else if (key === "loom_prefix_cache_hits_total") {
      prefixCacheHits = val;
    } else if (key.startsWith("loom_failover_total")) {
      failoversTotal += val;
    } else if (key === "loom_stale_requests_cancelled_total") {
      staleCancelled = val;
    } else if (key === "loom_cost_saved_usd_total") {
      costSavedUsd = val;
    } else if (key === "loom_inflight_requests") {
      inflight = val;
    }
  }

  return {
    requestsTotal,
    cacheHits,
    cacheMisses,
    prefixCacheHits,
    failoversTotal,
    staleCancelled,
    costSavedUsd,
    inflight,
    tierCounts,
    rawLines: lines.length,
  };
}

export async function fetchPrometheusMetrics(): Promise<ParsedPrometheusMetrics | null> {
  try {
    const res = await fetch("/api/proxy/metrics", { signal: AbortSignal.timeout(3500) });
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
}): Promise<PlaygroundResult> {
  const headers: Record<string, string> = {
    "Content-Type": "application/json",
  };
  if (opts.cacheBypass) {
    headers["X-Loom-Cache-Bypass"] = "true";
  }
  if (opts.forceStatus !== "none") {
    headers["X-Mock-Force-Status"] = opts.forceStatus;
  }
  if (opts.sessionId.trim()) {
    headers["X-Loom-Session-Id"] = opts.sessionId.trim();
  }

  const res = await fetch("/api/proxy/v1/chat/completions", {
    method: "POST",
    headers,
    body: JSON.stringify({
      model: "auto",
      stream: opts.stream,
      messages: [{ role: "user", content: opts.prompt }],
    }),
  });

  const cache = res.headers.get("x-loom-cache") ?? "MISS";
  const tier = res.headers.get("x-loom-tier") ?? "unknown";
  const decisionSource = res.headers.get("x-loom-decision-source") ?? "unknown";
  const latencyMs = res.headers.get("x-loom-latency-ms") ?? "0.000";
  const costSavedUsd = res.headers.get("x-loom-cost-saved-usd") ?? "0.000000";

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
      tier,
      decisionSource,
      latencyMs,
      costSavedUsd,
      promptTokens: 0,
      completionTokens: 0,
      errorMessage: errMsg,
    };
  }

  if (opts.stream) {
    const raw = await res.text();
    let combined = "";
    let model = "auto";
    let promptTokens = 0;
    let completionTokens = 0;
    for (const line of raw.split("\n")) {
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
        if (delta) combined += delta;
        if (chunk.usage) {
          promptTokens = chunk.usage.prompt_tokens ?? promptTokens;
          completionTokens = chunk.usage.completion_tokens ?? completionTokens;
        }
      } catch {
        // skip non-JSON SSE line
      }
    }
    return {
      status: res.status,
      content: combined.trim(),
      model,
      cache,
      tier,
      decisionSource,
      latencyMs,
      costSavedUsd,
      promptTokens,
      completionTokens,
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
    tier,
    decisionSource,
    latencyMs,
    costSavedUsd,
    promptTokens: data.usage?.prompt_tokens ?? 0,
    completionTokens: data.usage?.completion_tokens ?? 0,
  };
}
