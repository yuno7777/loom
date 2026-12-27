# JavaScript / TypeScript Integration Guide (Zero-Dependency OpenAI SDK)

Because Loom implements the OpenAI HTTP/SSE wire protocol (`/v1/chat/completions`, `/v1/embeddings`, `/v1/models`, `/v1/responses`), **JavaScript and TypeScript applications do not need a separate Loom SDK package** — point the official `openai` npm SDK directly at Loom and read `X-Loom-*` receipt headers when needed.

## 1. Two-Line Drop-In Setup (Node.js / Bun / Edge Runtime)

```ts
import OpenAI from "openai";

const client = new OpenAI({
  baseURL: process.env.LOOM_BASE_URL ?? "http://127.0.0.1:8080/v1",
  apiKey: process.env.LOOM_API_KEY ?? "loom-local-dev",
  defaultHeaders: {
    "X-Loom-Session-Id": "web-user-42",
  },
});

const completion = await client.chat.completions.create({
  model: "auto",
  messages: [{ role: "user", content: "Explain Rust ArcSwap in two sentences." }],
});
console.log(completion.choices[0]?.message?.content);
```

## 2. Inspecting `X-Loom-*` Telemetry & Cost Receipt Headers

Use `.withResponse()` from the official `openai` SDK to access routing tier, cache layer (`L1` / `L2` / `COALESCED`), actual spend, and W3C `traceparent` without extra dependencies:

```ts
export interface LoomReceipt {
  tier: string;
  cache: string;
  cacheLayer: string | null;
  decisionSource: string;
  confidence: number | null;
  actualCostUsd: number;
  costSavedUsd: number;
  latencyMs: number;
  traceparent: string | null;
}

export function extractLoomReceipt(headers: Headers): LoomReceipt {
  const num = (k: string) => Number.parseFloat(headers.get(k) ?? "0") || 0;
  const conf = headers.get("x-loom-decision-confidence");
  return {
    tier: headers.get("x-loom-tier") ?? "unknown",
    cache: headers.get("x-loom-cache") ?? "HIDDEN",
    cacheLayer: headers.get("x-loom-cache-layer"),
    decisionSource: headers.get("x-loom-decision-source") ?? "unknown",
    confidence: conf ? Number.parseFloat(conf) : null,
    actualCostUsd: num("x-loom-actual-cost-usd"),
    costSavedUsd: num("x-loom-cost-saved-usd"),
    latencyMs: num("x-loom-latency-ms"),
    traceparent: headers.get("traceparent"),
  };
}

const { data, response } = await client.chat.completions
  .create({
    model: "auto",
    temperature: 0,
    messages: [{ role: "user", content: "What is 2 + 2?" }],
  })
  .withResponse();

console.log(data.choices[0]?.message?.content, extractLoomReceipt(response.headers));
```

## 3. Incremental SSE Streaming & Session Cancellation

Passing a consistent `X-Loom-Session-Id` header allows Loom to cancel superseded in-flight streams (`HTTP 499`) automatically when a user edits or re-submits a prompt in a chat UI:

```ts
const stream = await client.chat.completions.create(
  {
    model: "auto",
    stream: true,
    messages: [{ role: "user", content: "Stream a haiku about caching." }],
  },
  {
    headers: {
      "X-Loom-Session-Id": "chat-thread-99",
      "X-Loom-Min-Tier": "local_medium",
    },
  },
);

for await (const chunk of stream) {
  process.stdout.write(chunk.choices[0]?.delta?.content ?? "");
}
```
