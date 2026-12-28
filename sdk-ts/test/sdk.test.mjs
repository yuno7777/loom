import assert from "node:assert/strict";
import http from "node:http";
import test from "node:test";
import { LoomApiError, LoomClient, parseLoomHeaders } from "../dist/index.js";

function startMockGateway() {
  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const bodyText = Buffer.concat(chunks).toString("utf8");
    const parsed = bodyText ? JSON.parse(bodyText) : {};

    if (req.url === "/v1/chat/completions" && parsed.stream === true) {
      res.writeHead(200, {
        "Content-Type": "text/event-stream",
        "X-Request-Id": "req-stream-1",
        "X-Loom-Tier": "local_small",
        "X-Loom-Cache": "MISS",
        "X-Loom-Decision-Source": "embedded_rust_int8_student",
        "X-Loom-Decision-Confidence": "0.9721",
        "X-Loom-Net-Saved-Usd": "0.004210",
        traceparent: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
      });
      res.write(
        'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","model":"loom-local-small-8b","choices":[{"index":0,"delta":{"content":"Hello "},"finish_reason":null}]}\n\n',
      );
      res.write(
        'data: {"id":"chatcmpl-1","object":"chat.completion.chunk","model":"loom-local-small-8b","choices":[{"index":0,"delta":{"content":"Loom!"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2}}\n\n',
      );
      res.write("data: [DONE]\n\n");
      res.end();
      return;
    }

    if (req.url === "/v1/chat/completions") {
      if (req.headers.authorization !== "Bearer sk-test-key") {
        res.writeHead(401, { "Content-Type": "application/json", "X-Request-Id": "req-err-401" });
        res.end(
          JSON.stringify({
            error: { message: "Invalid API key.", type: "authentication_error", code: "invalid_api_key" },
          }),
        );
        return;
      }
      res.writeHead(200, {
        "Content-Type": "application/json",
        "X-Request-Id": "req-json-1",
        "X-Loom-Tier": "local_small",
        "X-Loom-Cache": "HIT",
        "X-Loom-Cache-Layer": "L1",
        "X-Loom-Decision-Source": "cache",
        "X-Loom-Actual-Cost-Usd": "0.000000",
        "X-Loom-Cost-Saved-Usd": "0.005120",
        "X-Loom-Net-Saved-Usd": "0.005120",
        "X-Loom-Speculative": "DRAFT_ACCEPTED",
      });
      res.end(
        JSON.stringify({
          id: "chatcmpl-json-1",
          object: "chat.completion",
          model: "loom-local-small-8b",
          choices: [{ index: 0, message: { role: "assistant", content: "Tokyo" }, finish_reason: "stop" }],
          usage: { prompt_tokens: 9, completion_tokens: 1, total_tokens: 10 },
        }),
      );
      return;
    }

    if (req.url === "/v1/responses" && parsed.stream === true) {
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      res.write('event: response.created\ndata: {"type":"response.created","response":{"id":"resp_1"}}\n\n');
      res.write('event: response.output_text.delta\ndata: {"type":"response.output_text.delta","delta":"OK"}\n\n');
      res.write('event: response.completed\ndata: {"type":"response.completed","response":{"id":"resp_1"}}\n\n');
      res.end();
      return;
    }

    if (req.url === "/admin/decide/explain") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          dry_run: true,
          estimated_prompt_tokens: 12,
          estimated_completion_tokens: 256,
          selected_tier: "local_small",
          decision_source: "embedded_rust_int8_student",
          confidence: 0.99,
          blocked: false,
          escalation_reason: null,
          embedded_stage1_tier: "local_small",
          tier_projections: [],
        }),
      );
      return;
    }

    if (req.url === "/v1/mcp/tools/call") {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          server: parsed.server,
          tool: parsed.name,
          quarantined: false,
          injection_probability: 0.02,
          redactions: 1,
          result: { ok: true },
        }),
      );
      return;
    }

    res.writeHead(404);
    res.end();
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({ server, baseUrl: `http://127.0.0.1:${addr.port}` });
    });
  });
}

test("LoomClient chat, streaming SSE, Responses SSE, explainRoute, MCP, and error handling", async () => {
  const { server, baseUrl } = await startMockGateway();
  try {
    const client = new LoomClient({ baseUrl, apiKey: "sk-test-key" });

    // 1. Non-streaming chat + Loom receipt headers
    const chatRes = await client.chat(
      { messages: [{ role: "user", content: "Capital of Japan?" }] },
      { speculative: true },
    );
    assert.equal(chatRes.status, 200);
    assert.equal(chatRes.content, "Tokyo");
    assert.equal(chatRes.receipt.tier, "local_small");
    assert.equal(chatRes.receipt.cacheStatus, "HIT");
    assert.equal(chatRes.receipt.cacheLayer, "L1");
    assert.equal(chatRes.receipt.speculativeStatus, "DRAFT_ACCEPTED");
    assert.equal(chatRes.receipt.netSavedUsd, 0.00512);

    // 2. Auth error surfaces typed LoomApiError
    const badClient = new LoomClient({ baseUrl, apiKey: "sk-wrong" });
    await assert.rejects(
      () => badClient.chat({ messages: [{ role: "user", content: "hi" }] }),
      (err) => {
        assert.ok(err instanceof LoomApiError);
        assert.equal(err.status, 401);
        assert.equal(err.code, "invalid_api_key");
        assert.equal(err.requestId, "req-err-401");
        return true;
      },
    );

    // 3. Incremental SSE streamChat
    let streamed = "";
    let lastReceipt = null;
    for await (const chunk of client.streamChat({
      messages: [{ role: "user", content: "Say hello" }],
    })) {
      streamed += chunk.content;
      lastReceipt = chunk.receipt;
    }
    assert.equal(streamed, "Hello Loom!");
    assert.equal(lastReceipt?.decisionConfidence, 0.9721);
    assert.match(lastReceipt?.traceparent ?? "", /^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);

    // 4. Responses SSE streaming
    const events = [];
    for await (const ev of client.streamResponses({ input: "ping" })) {
      events.push(ev.event);
    }
    assert.deepEqual(events, [
      "response.created",
      "response.output_text.delta",
      "response.completed",
    ]);

    // 5. Dry-run explainRoute & Guardrailed MCP tool call
    const explained = await client.explainRoute([{ role: "user", content: "2+2?" }]);
    assert.equal(explained.dry_run, true);
    assert.equal(explained.selected_tier, "local_small");

    const mcp = await client.mcpCallTool("docs_server", "search", { q: "loom" });
    assert.equal(mcp.quarantined, false);
    assert.equal(mcp.redactions, 1);

    // 6. Direct header parser helper
    const h = parseLoomHeaders(new Headers({ "x-loom-tool-quarantine": "active", "x-loom-latency-ms": "1.25" }));
    assert.equal(h.toolQuarantine, true);
    assert.equal(h.latencyMs, 1.25);
  } finally {
    server.close();
  }
});
