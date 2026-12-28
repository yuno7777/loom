/**
 * @loom-gateway/sdk — Zero-dependency TypeScript/JavaScript SDK for the Loom LLM Inference Gateway.
 *
 * Works in Node.js 20+, Deno, Bun, Cloudflare Workers, and modern browsers using standard Fetch & Streams.
 */

export type LoomTier = "local_small" | "local_medium" | "frontier_reasoning" | string;

export interface ChatMessage {
  role: "system" | "user" | "assistant" | "tool" | "developer";
  content: string | Array<Record<string, unknown>> | null;
  name?: string;
  tool_call_id?: string;
  tool_calls?: Array<Record<string, unknown>>;
}

export interface ChatCompletionRequest {
  model?: string;
  messages: ChatMessage[];
  stream?: boolean;
  temperature?: number;
  top_p?: number;
  max_tokens?: number;
  max_completion_tokens?: number;
  tools?: Array<Record<string, unknown>>;
  tool_choice?: unknown;
  response_format?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface LoomRequestOptions {
  sessionId?: string;
  cacheBypass?: boolean;
  minTier?: LoomTier;
  region?: string;
  speculative?: boolean;
  headers?: Record<string, string>;
  signal?: AbortSignal;
}

export interface LoomReceiptHeaders {
  requestId: string | null;
  traceparent: string | null;
  cacheStatus: string | null;
  cacheLayer: string | null;
  tier: string | null;
  decisionSource: string | null;
  decisionConfidence: number | null;
  escalationReason: string | null;
  latencyMs: number | null;
  costSavedUsd: number | null;
  actualCostUsd: number | null;
  decisionCostUsd: number | null;
  netSavedUsd: number | null;
  costStatus: string | null;
  budgetAction: string | null;
  speculativeStatus: string | null;
  toolQuarantine: boolean;
}

export interface ChatCompletionUsage {
  prompt_tokens?: number;
  completion_tokens?: number;
  total_tokens?: number;
  [key: string]: unknown;
}

export interface ChatCompletionResponse {
  id: string;
  object: string;
  created?: number;
  model: string;
  choices: Array<{
    index: number;
    message?: {
      role?: string;
      content?: string | null;
      tool_calls?: Array<Record<string, unknown>>;
    };
    finish_reason?: string | null;
  }>;
  usage?: ChatCompletionUsage;
  [key: string]: unknown;
}

export interface LoomChatResult {
  status: number;
  data: ChatCompletionResponse;
  content: string;
  receipt: LoomReceiptHeaders;
}

export interface LoomStreamChunk {
  content: string;
  model: string | null;
  finishReason: string | null;
  toolCalls: Array<Record<string, unknown>> | null;
  usage: ChatCompletionUsage | null;
  raw: Record<string, unknown>;
  receipt: LoomReceiptHeaders;
}

export interface ResponsesSseEvent {
  event: string;
  data: Record<string, unknown>;
}

export interface DecideExplainResponse {
  dry_run: boolean;
  estimated_prompt_tokens: number;
  estimated_completion_tokens: number;
  selected_tier: string;
  decision_source: string;
  confidence: number;
  blocked: boolean;
  escalation_reason: string | null;
  embedded_stage1_tier: string;
  tier_projections: Array<{
    tier: string;
    model_id: string;
    projected_usd: number;
    context_window: number;
  }>;
}

export interface McpToolCallResult {
  server: string;
  tool: string;
  quarantined: boolean;
  injection_probability: number;
  redactions: number;
  result: unknown;
}

export interface LoomClientConfig {
  baseUrl?: string;
  apiKey?: string;
  defaultHeaders?: Record<string, string>;
  fetchImpl?: typeof fetch;
}

export class LoomApiError extends Error {
  readonly status: number;
  readonly code: string | null;
  readonly errorType: string | null;
  readonly requestId: string | null;
  readonly body: unknown;

  constructor(
    message: string,
    status: number,
    code: string | null,
    errorType: string | null,
    requestId: string | null,
    body: unknown,
  ) {
    super(message);
    this.name = "LoomApiError";
    this.status = status;
    this.code = code;
    this.errorType = errorType;
    this.requestId = requestId;
    this.body = body;
  }
}

function parseOptionalFloat(val: string | null): number | null {
  if (val === null || val.trim() === "") return null;
  const n = Number.parseFloat(val);
  return Number.isNaN(n) ? null : n;
}

/**
 * Parses Loom's zero-overhead routing, cost-ledger, caching, and tracing HTTP response headers.
 */
export function parseLoomHeaders(headers: Headers): LoomReceiptHeaders {
  return {
    requestId: headers.get("x-request-id"),
    traceparent: headers.get("traceparent"),
    cacheStatus: headers.get("x-loom-cache"),
    cacheLayer: headers.get("x-loom-cache-layer"),
    tier: headers.get("x-loom-tier"),
    decisionSource: headers.get("x-loom-decision-source"),
    decisionConfidence: parseOptionalFloat(headers.get("x-loom-decision-confidence")),
    escalationReason: headers.get("x-loom-escalation-reason"),
    latencyMs: parseOptionalFloat(headers.get("x-loom-latency-ms")),
    costSavedUsd: parseOptionalFloat(headers.get("x-loom-cost-saved-usd")),
    actualCostUsd: parseOptionalFloat(headers.get("x-loom-actual-cost-usd")),
    decisionCostUsd: parseOptionalFloat(headers.get("x-loom-decision-cost-usd")),
    netSavedUsd: parseOptionalFloat(headers.get("x-loom-net-saved-usd")),
    costStatus: headers.get("x-loom-cost-status"),
    budgetAction: headers.get("x-loom-budget-action"),
    speculativeStatus: headers.get("x-loom-speculative"),
    toolQuarantine: headers.get("x-loom-tool-quarantine") === "active",
  };
}

export class LoomClient {
  readonly baseUrl: string;
  private readonly apiKey: string | undefined;
  private readonly defaultHeaders: Record<string, string>;
  private readonly fetchImpl: typeof fetch;

  constructor(config: LoomClientConfig = {}) {
    this.baseUrl = (config.baseUrl ?? "http://127.0.0.1:8080").replace(/\/+$/, "");
    this.apiKey = config.apiKey;
    this.defaultHeaders = { ...(config.defaultHeaders ?? {}) };
    this.fetchImpl = config.fetchImpl ?? globalThis.fetch;
  }

  private buildHeaders(opts?: LoomRequestOptions): Record<string, string> {
    const hdrs: Record<string, string> = {
      "Content-Type": "application/json",
      ...this.defaultHeaders,
      ...(opts?.headers ?? {}),
    };
    if (this.apiKey && !hdrs.Authorization && !hdrs.authorization) {
      hdrs.Authorization = `Bearer ${this.apiKey}`;
    }
    if (opts?.sessionId) hdrs["X-Loom-Session-Id"] = opts.sessionId;
    if (opts?.cacheBypass) hdrs["X-Loom-Cache-Bypass"] = "true";
    if (opts?.minTier) hdrs["X-Loom-Min-Tier"] = opts.minTier;
    if (opts?.region) hdrs["X-Loom-Region"] = opts.region;
    if (opts?.speculative) hdrs["X-Loom-Speculative"] = "true";
    return hdrs;
  }

  private async handleError(res: Response): Promise<never> {
    let body: unknown = null;
    let message = `Loom HTTP ${res.status}`;
    let code: string | null = null;
    let errorType: string | null = null;
    try {
      body = await res.json();
      if (body && typeof body === "object" && "error" in body) {
        const errObj = (body as { error?: Record<string, unknown> }).error;
        if (errObj) {
          if (typeof errObj.message === "string") message = errObj.message;
          if (typeof errObj.code === "string") code = errObj.code;
          if (typeof errObj.type === "string") errorType = errObj.type;
        }
      }
    } catch {
      // ignore non-JSON body
    }
    throw new LoomApiError(
      message,
      res.status,
      code,
      errorType,
      res.headers.get("x-request-id"),
      body,
    );
  }

  /**
   * Executes a non-streaming OpenAI-compatible chat completion through Loom and returns parsed receipt headers.
   */
  async chat(
    request: ChatCompletionRequest,
    options?: LoomRequestOptions,
  ): Promise<LoomChatResult> {
    const res = await this.fetchImpl(`${this.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ model: "auto", ...request, stream: false }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    const data = (await res.json()) as ChatCompletionResponse;
    const content = data.choices?.[0]?.message?.content ?? "";
    return {
      status: res.status,
      data,
      content,
      receipt: parseLoomHeaders(res.headers),
    };
  }

  /**
   * Streams canonical OpenAI SSE chunks from Loom (including translated Anthropic, Gemini, Vertex, and Bedrock streams).
   */
  async *streamChat(
    request: ChatCompletionRequest,
    options?: LoomRequestOptions,
  ): AsyncGenerator<LoomStreamChunk, void, void> {
    const res = await this.fetchImpl(`${this.baseUrl}/v1/chat/completions`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ model: "auto", ...request, stream: true }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    if (!res.body) return;

    const receipt = parseLoomHeaders(res.headers);
    const reader = res.body.getReader();
    const decoder = new TextDecoder("utf-8");
    let buffer = "";

    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";

        for (const rawLine of lines) {
          const line = rawLine.trim();
          if (!line.startsWith("data:")) continue;
          const payload = line.slice(5).trim();
          if (!payload || payload === "[DONE]") continue;
          try {
            const parsed = JSON.parse(payload) as Record<string, unknown>;
            const choices = parsed.choices as Array<Record<string, unknown>> | undefined;
            const first = choices?.[0];
            const delta = first?.delta as Record<string, unknown> | undefined;
            yield {
              content: typeof delta?.content === "string" ? delta.content : "",
              model: typeof parsed.model === "string" ? parsed.model : null,
              finishReason:
                typeof first?.finish_reason === "string" ? first.finish_reason : null,
              toolCalls: Array.isArray(delta?.tool_calls)
                ? (delta.tool_calls as Array<Record<string, unknown>>)
                : null,
              usage:
                parsed.usage && typeof parsed.usage === "object"
                  ? (parsed.usage as ChatCompletionUsage)
                  : null,
              raw: parsed,
              receipt,
            };
          } catch {
            // skip malformed SSE event
          }
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  /**
   * Streams OpenAI Responses API events (`response.created`, `response.output_text.delta`, `response.completed`).
   */
  async *streamResponses(
    request: { model?: string; input: string | Array<Record<string, unknown>>; [key: string]: unknown },
    options?: LoomRequestOptions,
  ): AsyncGenerator<ResponsesSseEvent, void, void> {
    const res = await this.fetchImpl(`${this.baseUrl}/v1/responses`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ model: "auto", ...request, stream: true }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    if (!res.body) return;

    const reader = res.body.getReader();
    const decoder = new TextDecoder("utf-8");
    let buffer = "";
    let currentEvent = "message";

    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        const lines = buffer.split("\n");
        buffer = lines.pop() ?? "";
        for (const rawLine of lines) {
          const line = rawLine.trim();
          if (line.startsWith("event:")) {
            currentEvent = line.slice(6).trim();
          } else if (line.startsWith("data:")) {
            const payload = line.slice(5).trim();
            if (!payload || payload === "[DONE]") continue;
            try {
              yield {
                event: currentEvent,
                data: JSON.parse(payload) as Record<string, unknown>,
              };
            } catch {
              // skip malformed event
            }
          }
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  /**
   * Dry-run routing decision & tier cost projection with zero upstream LLM spend.
   */
  async explainRoute(
    messages: ChatMessage[],
    options?: LoomRequestOptions,
  ): Promise<DecideExplainResponse> {
    const res = await this.fetchImpl(`${this.baseUrl}/admin/decide/explain`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ model: "auto", messages }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    return (await res.json()) as DecideExplainResponse;
  }

  /**
   * Lists tools from a policy-allowlisted MCP server via Loom's Guardrailed MCP Gateway.
   */
  async mcpListTools(server: string, options?: LoomRequestOptions): Promise<Record<string, unknown>> {
    const res = await this.fetchImpl(`${this.baseUrl}/v1/mcp/tools/list`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ server }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    return (await res.json()) as Record<string, unknown>;
  }

  /**
   * Invokes an allowlisted MCP tool through Loom's indirect-prompt-injection & secret-redaction guardrail.
   */
  async mcpCallTool(
    server: string,
    name: string,
    args: Record<string, unknown> = {},
    options?: LoomRequestOptions,
  ): Promise<McpToolCallResult> {
    const res = await this.fetchImpl(`${this.baseUrl}/v1/mcp/tools/call`, {
      method: "POST",
      headers: this.buildHeaders(options),
      body: JSON.stringify({ server, name, arguments: args }),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    return (await res.json()) as McpToolCallResult;
  }

  async health(signal?: AbortSignal): Promise<Record<string, unknown>> {
    const res = await this.fetchImpl(`${this.baseUrl}/healthz`, { signal });
    if (!res.ok) await this.handleError(res);
    return (await res.json()) as Record<string, unknown>;
  }

  async researchStats(options?: LoomRequestOptions): Promise<Record<string, unknown>> {
    const res = await this.fetchImpl(`${this.baseUrl}/admin/research/stats`, {
      headers: this.buildHeaders(options),
      signal: options?.signal,
    });
    if (!res.ok) await this.handleError(res);
    return (await res.json()) as Record<string, unknown>;
  }
}
