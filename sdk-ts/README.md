# `@loom-gateway/sdk`

Zero-dependency TypeScript & JavaScript client for the [Loom](https://github.com/yuno7777/loom) LLM Inference Gateway.

- Built on standard Web `fetch` & `ReadableStream` (Node.js 20+, Deno, Bun, Cloudflare Workers, Browsers).
- First-class parsing of Loom's 5-component Cost Ledger & routing receipt headers (`X-Loom-Tier`, `X-Loom-Cache`, `X-Loom-Actual-Cost-Usd`, `X-Loom-Net-Saved-Usd`, `X-Loom-Speculative`, `traceparent`).
- Incremental SSE streaming for both `/v1/chat/completions` and `/v1/responses`.
- Dry-run routing explainability (`explainRoute`) and Guardrailed MCP Tool Gateway helpers (`mcpListTools`, `mcpCallTool`).

## Quickstart

```ts
import { LoomClient } from "@loom-gateway/sdk";

const loom = new LoomClient({
  baseUrl: "http://127.0.0.1:8080",
  apiKey: process.env.LOOM_API_KEY,
});

const res = await loom.chat({
  model: "auto",
  messages: [{ role: "user", content: "What is the capital of Japan?" }],
});
console.log(res.content, res.receipt.tier, res.receipt.netSavedUsd);

for await (const chunk of loom.streamChat({
  messages: [{ role: "user", content: "Write a 3-line Rust hello world." }],
})) {
  process.stdout.write(chunk.content);
}
```
