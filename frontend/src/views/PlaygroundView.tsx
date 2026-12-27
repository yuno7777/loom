import { useState } from "react";
import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { Banner } from "@astryxdesign/core/Banner";
import { TextArea } from "@astryxdesign/core/TextArea";
import { TextInput } from "@astryxdesign/core/TextInput";
import { Switch } from "@astryxdesign/core/Switch";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { MetadataList, MetadataListItem } from "@astryxdesign/core/MetadataList";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { Divider } from "@astryxdesign/core/Divider";
import { Icon } from "@astryxdesign/core/Icon";
import { PlayIcon, ArrowPathIcon, SparklesIcon, BoltIcon } from "@heroicons/react/24/outline";

import {
  explainRoutingDecision,
  sendChatCompletion,
  type BillingTraceEvent,
  type DecideExplainResult,
  type PlaygroundResult,
  type TierCostProjection,
} from "../api/loomApi";
import {
  INITIAL_TRACE_HISTORY,
  PLAYGROUND_PRESETS,
  type SampleRequestTrace,
} from "../data/benchmarks";

interface PlaygroundViewProps {
  apiKey: string;
  liveTraces: BillingTraceEvent[] | null;
  onRefreshTraces: () => void;
}

const DEFAULT_RESULT: PlaygroundResult = {
  status: 200,
  content: "[static-snapshot] Send a request or click Explain (Dry-Run) to test live routing.",
  model: "loom-local-small-8b",
  cache: "HIT",
  cacheLayer: "L1",
  tier: "local_small",
  decisionSource: "fast_router_int8",
  confidence: "0.9600",
  escalationReason: null,
  latencyMs: "0.788",
  ttftMs: null,
  costSavedUsd: "0.000278",
  actualCostUsd: "0.000000",
  costStatus: "final",
  traceparent: null,
  toolQuarantine: false,
  promptTokens: 8,
  completionTokens: 16,
  isLive: false,
};

interface ProjectionRow extends Record<string, unknown> {
  id: string;
  tier: string;
  modelId: string;
  projectedUsd: string;
  contextWindow: string;
  selected: boolean;
}

export function PlaygroundView({ apiKey, liveTraces, onRefreshTraces }: PlaygroundViewProps) {
  const [prompt, setPrompt] = useState(PLAYGROUND_PRESETS[0].prompt);
  const [stream, setStream] = useState(true);
  const [cacheBypass, setCacheBypass] = useState(false);
  const [forceStatus, setForceStatus] = useState<"none" | "429" | "502">("none");
  const [sessionId, setSessionId] = useState("console-session-01");
  const [isSending, setIsSending] = useState(false);
  const [isExplaining, setIsExplaining] = useState(false);
  const [result, setResult] = useState<PlaygroundResult>(DEFAULT_RESULT);
  const [streamingContent, setStreamingContent] = useState<string>("");
  const [liveTtftMs, setLiveTtftMs] = useState<number | null>(null);
  const [explainResult, setExplainResult] = useState<DecideExplainResult | null>(null);
  const [localTraces, setLocalTraces] = useState<SampleRequestTrace[]>([]);
  const [notice, setNotice] = useState<string | null>(null);

  const handleSend = async () => {
    if (!prompt.trim()) return;
    setIsSending(true);
    setNotice(null);
    setStreamingContent("");
    setLiveTtftMs(null);
    try {
      const res = await sendChatCompletion({
        prompt,
        stream,
        cacheBypass,
        forceStatus,
        sessionId,
        apiKey,
        onToken: (acc, ttft) => {
          setStreamingContent(acc);
          setLiveTtftMs(ttft);
        },
      });
      setResult(res);
      setStreamingContent(res.content);
      const now = new Date().toLocaleTimeString([], {
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
      });
      setLocalTraces((prev) => [
        {
          id: `live-${Date.now()}`,
          timestamp: now,
          promptPreview: prompt.slice(0, 52),
          status: res.status,
          tier: res.tier,
          cache: res.cache,
          decisionSource: res.decisionSource,
          confidence: res.confidence ?? "—",
          latencyMs: `${res.latencyMs} ms`,
          actualSpendUsd: `$${res.actualCostUsd}`,
          costSavedUsd: `$${res.costSavedUsd}`,
          origin: "LIVE",
        },
        ...prev.slice(0, 14),
      ]);
      onRefreshTraces();
    } catch {
      setNotice(
        "Unable to reach loom-proxy on http://127.0.0.1:8080. Start the Loom stack to send live requests.",
      );
    } finally {
      setIsSending(false);
    }
  };

  // Demonstrate session-scoped cancellation (HTTP 499) by firing two overlapping requests on the same session (LOOM-UI-002)
  const handleSupersedingDemo = async () => {
    if (!prompt.trim()) return;
    setIsSending(true);
    setNotice("Dispatching overlapping requests on the same X-Loom-Session-Id to trigger 499 cancellation...");
    try {
      const p1 = sendChatCompletion({
        prompt: `${prompt} [first-request-to-be-cancelled]`,
        stream: true,
        cacheBypass: true,
        forceStatus: "none",
        sessionId,
        apiKey,
      });
      await new Promise((r) => window.setTimeout(r, 15));
      const p2 = sendChatCompletion({
        prompt: `${prompt} [superseding-request]`,
        stream: false,
        cacheBypass: true,
        forceStatus: "none",
        sessionId,
        apiKey,
      });
      const [r1, r2] = await Promise.all([p1, p2]);
      setResult(r2);
      setNotice(
        `First request finished with HTTP ${r1.status} (${r1.tier}); superseding request finished with HTTP ${r2.status} (${r2.tier}).`,
      );
      onRefreshTraces();
    } catch {
      setNotice("Unable to run superseding demo while loom-proxy is offline.");
    } finally {
      setIsSending(false);
    }
  };

  // Dry-run routing explanation & multi-tier cost comparison (LOOM-UI-005)
  const handleExplain = async () => {
    if (!prompt.trim()) return;
    setIsExplaining(true);
    setNotice(null);
    const explained = await explainRoutingDecision(prompt, apiKey);
    if (explained) {
      setExplainResult(explained);
    } else {
      setNotice("Dry-run explain requires loom-proxy (:8080) to be reachable (and valid API key if auth enabled).");
    }
    setIsExplaining(false);
  };

  const serverTraceRows: SampleRequestTrace[] = (liveTraces ?? []).map((t) => ({
    id: `srv-${t.request_id}-${t.timestamp_unix_ms}`,
    timestamp: new Date(t.timestamp_unix_ms).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    }),
    promptPreview: `${t.tenant_id} · ${t.model} (${t.prompt_tokens}/${t.completion_tokens} tok)`,
    status: t.status_code,
    tier: t.tier,
    cache: t.cache_status,
    decisionSource: t.decision_source,
    confidence: t.decision_confidence.toFixed(2),
    latencyMs: `${t.latency_ms.toFixed(2)} ms`,
    actualSpendUsd: `$${t.actual_upstream_usd.toFixed(6)}`,
    costSavedUsd: `$${t.net_saved_usd.toFixed(6)}`,
    origin: "LIVE",
  }));

  const displayedTraces =
    serverTraceRows.length > 0
      ? serverTraceRows.slice(0, 20)
      : localTraces.length > 0
        ? localTraces.slice(0, 20)
        : INITIAL_TRACE_HISTORY;

  const settledTrace =
    result.isLive && result.costStatus === "pending" && liveTraces && liveTraces.length > 0
      ? liveTraces.find(
          (t) =>
            t.tier === result.tier &&
            t.model === result.model &&
            t.status_code === result.status,
        ) ?? liveTraces[0]
      : null;

  const displayActualCostUsd = settledTrace
    ? settledTrace.actual_upstream_usd.toFixed(6)
    : result.actualCostUsd;
  const displayCostSavedUsd = settledTrace
    ? settledTrace.net_saved_usd.toFixed(6)
    : result.costSavedUsd;
  const displayCostStatus = settledTrace ? "final" : result.costStatus;

  const isTracesLive = localTraces.length > 0 || serverTraceRows.length > 0;

  const projectionRows: ProjectionRow[] = (explainResult?.tier_projections ?? []).map(
    (p: TierCostProjection) => ({
      id: p.tier,
      tier: p.tier,
      modelId: p.model_id,
      projectedUsd: `$${p.projected_usd.toFixed(6)}`,
      contextWindow: p.context_window.toLocaleString(),
      selected: p.tier === explainResult?.selected_tier,
    }),
  );

  const projectionColumns: TableColumn<ProjectionRow>[] = [
    {
      key: "tier",
      header: "Tier",
      width: pixel(260),
      renderCell: (r) => (
        <HStack gap={2} vAlign="center">
          <Text type="code" weight="medium">
            {r.tier}
          </Text>
          {r.selected && <Badge label="Selected" variant="success" />}
        </HStack>
      ),
    },
    { key: "modelId", header: "Model ID", width: proportional(1) },
    {
      key: "contextWindow",
      header: "Context window",
      width: pixel(130),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.contextWindow}
        </Text>
      ),
    },
    {
      key: "projectedUsd",
      header: "Projected req cost",
      width: pixel(145),
      renderCell: (r) => (
        <Text type="body" weight="semibold" hasTabularNumbers>
          {r.projectedUsd}
        </Text>
      ),
    },
  ];

  const traceColumns: TableColumn<SampleRequestTrace>[] = [
    { key: "timestamp", header: "Time", width: pixel(105) },
    { key: "promptPreview", header: "Request / Model", width: proportional(1) },
    {
      key: "tier",
      header: "Tier",
      width: pixel(165),
      renderCell: (r) => <Text type="code">{r.tier}</Text>,
    },
    {
      key: "cache",
      header: "Cache",
      width: pixel(95),
      renderCell: (r) => (
        <Badge
          label={r.cache}
          variant={
            r.cache === "HIT" || r.cache === "COALESCED"
              ? "success"
              : r.cache === "BYPASS"
                ? "warning"
                : "neutral"
          }
        />
      ),
    },
    {
      key: "decisionSource",
      header: "Source (Conf)",
      width: pixel(160),
      renderCell: (r) => (
        <Text type="supporting" color="secondary" hasTabularNumbers>
          {r.decisionSource} ({r.confidence})
        </Text>
      ),
    },
    {
      key: "latencyMs",
      header: "Latency",
      width: pixel(95),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.latencyMs}
        </Text>
      ),
    },
    {
      key: "actualSpendUsd",
      header: "Actual / Saved",
      width: pixel(155),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.actualSpendUsd} / {r.costSavedUsd}
        </Text>
      ),
    },
  ];

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Interactive routing &amp; explainability workbench
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Routing Playground
          </Heading>
          <Text type="supporting" color="secondary">
            Stream live SSE tokens incrementally, test session cancellation (499), or dry-run multi-tier routing cost projections with zero LLM spend.
          </Text>
        </VStack>
        <HStack gap={2} wrap="wrap">
          <Button
            label="Reset"
            variant="secondary"
            size="md"
            icon={<Icon icon={ArrowPathIcon} size="sm" />}
            onClick={() => {
              setPrompt(PLAYGROUND_PRESETS[0].prompt);
              setStream(true);
              setCacheBypass(false);
              setForceStatus("none");
              setSessionId("console-session-01");
              setExplainResult(null);
              setNotice(null);
            }}
          />
          <Button
            label={isExplaining ? "Explaining..." : "Explain (Dry-Run)"}
            variant="secondary"
            size="md"
            icon={<Icon icon={SparklesIcon} size="sm" />}
            onClick={handleExplain}
            isLoading={isExplaining}
          />
          <Button
            label="Test 499 Supersede"
            variant="secondary"
            size="md"
            icon={<Icon icon={BoltIcon} size="sm" />}
            onClick={handleSupersedingDemo}
            isDisabled={isSending}
          />
          <Button
            label={isSending ? "Streaming..." : "Send request"}
            variant="primary"
            size="md"
            icon={<Icon icon={PlayIcon} size="sm" />}
            onClick={handleSend}
            isLoading={isSending}
          />
        </HStack>
      </HStack>

      {notice && <Banner status="info" title={notice} />}

      {/* Dry-Run Multi-Tier Cost Comparison Panel (LOOM-UI-005) */}
      {explainResult && (
        <Card padding={5}>
          <VStack gap={4}>
            <HStack hAlign="between" vAlign="center" wrap="wrap" gap={2}>
              <VStack gap={0.5}>
                <HStack gap={2} vAlign="center">
                  <Heading level={4} accessibilityLevel={2}>
                    Dry-run routing explanation &amp; multi-tier cost projection
                  </Heading>
                  <Badge label="ZERO LLM SPEND" variant="success" />
                </HStack>
                <Text type="supporting" color="secondary">
                  Selected {explainResult.selected_tier} via {explainResult.decision_source} (confidence{" "}
                  {(explainResult.confidence * 100).toFixed(1)}%) · Est. {explainResult.estimated_prompt_tokens}{" "}
                  prompt / {explainResult.estimated_completion_tokens} output tokens.
                </Text>
              </VStack>
              <Badge
                label={explainResult.blocked ? "BLOCKED (INJECTION)" : "SAFE"}
                variant={explainResult.blocked ? "error" : "success"}
              />
            </HStack>
            <Table<ProjectionRow>
              data={projectionRows}
              columns={projectionColumns}
              idKey="id"
              density="compact"
              dividers="rows"
              hasHover
            />
          </VStack>
        </Card>
      )}

      <Grid columns={{ minWidth: 380, max: 2, repeat: "fit" }} gap={4}>
        {/* Left: Request Composer */}
        <Card padding={5}>
          <VStack gap={4}>
            <VStack gap={1}>
              <Heading level={4} accessibilityLevel={2}>
                Request payload
              </Heading>
              <Text type="supporting" color="secondary">
                Choose a preset or enter a custom prompt to test Fast-First INT8 routing, L1/L2 caching, failover, or edge injection blocking.
              </Text>
            </VStack>

            <HStack gap={2} wrap="wrap">
              {PLAYGROUND_PRESETS.map((preset) => (
                <Button
                  key={preset.id}
                  label={preset.label}
                  variant={prompt === preset.prompt ? "primary" : "secondary"}
                  size="sm"
                  onClick={() => setPrompt(preset.prompt)}
                />
              ))}
            </HStack>

            <TextArea
              label="User message"
              description="Sent as messages[0].content with model='auto'."
              value={prompt}
              onChange={(val) => setPrompt(val)}
              rows={4}
              width="100%"
            />

            <Divider />

            <Grid columns={{ minWidth: 180, max: 2, repeat: "fit" }} gap={3}>
              <Switch
                label="Incremental SSE stream"
                description="Live ReadableStream token rendering"
                value={stream}
                onChange={setStream}
              />
              <Switch
                label="Bypass Redis/L1 cache"
                description="X-Loom-Cache-Bypass: true"
                value={cacheBypass}
                onChange={setCacheBypass}
              />
            </Grid>

            <VStack gap={1.5}>
              <Text type="label" weight="medium">
                Deterministic fault injection (X-Mock-Force-Status)
              </Text>
              <SegmentedControl
                label="Forced fault status"
                value={forceStatus}
                onChange={(v) => setForceStatus(v as "none" | "429" | "502")}
                size="sm"
              >
                <SegmentedControlItem value="none" label="None (Healthy)" />
                <SegmentedControlItem value="429" label="Force 429 (Failover)" />
                <SegmentedControlItem value="502" label="Force 502 (Failover)" />
              </SegmentedControl>
            </VStack>

            <TextInput
              label="Session ID (X-Loom-Session-Id)"
              description="Superseding requests on the same session cancel older in-flight streams."
              value={sessionId}
              onChange={(v) => setSessionId(v)}
              width="100%"
            />
          </VStack>
        </Card>

        {/* Right: Live Receipt Headers & Streaming Output */}
        <Card padding={5}>
          <VStack gap={4}>
            <HStack hAlign="between" vAlign="center">
              <HStack gap={2} vAlign="center">
                <Heading level={4} accessibilityLevel={2}>
                  Routing receipt &amp; response
                </Heading>
                <Badge
                  label={result.isLive ? "LIVE" : "STATIC SNAPSHOT"}
                  variant={result.isLive ? "success" : "neutral"}
                />
              </HStack>
              <Badge
                label={`HTTP ${result.status}`}
                variant={result.status === 200 ? "success" : "error"}
              />
            </HStack>

            <MetadataList columns={2}>
              <MetadataListItem label="X-Loom-Cache">
                <Badge
                  label={result.cacheLayer ? `${result.cache} (${result.cacheLayer})` : result.cache}
                  variant={
                    result.cache === "HIT" || result.cache === "COALESCED"
                      ? "success"
                      : result.cache === "BYPASS"
                        ? "warning"
                        : "neutral"
                  }
                />
              </MetadataListItem>
              <MetadataListItem label="X-Loom-Tier">
                <Text type="code" weight="medium">
                  {result.tier}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Decision Source / Conf">
                <Text type="code">
                  {result.decisionSource}
                  {result.confidence ? ` (${result.confidence})` : ""}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Proxy Overhead / TTFT">
                <Text type="body" weight="semibold" hasTabularNumbers>
                  {result.latencyMs} ms
                  {liveTtftMs !== null || result.ttftMs !== null
                    ? ` · TTFT ${liveTtftMs ?? result.ttftMs} ms`
                    : ""}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Actual Spend / Saved">
                <Text type="body" weight="semibold" hasTabularNumbers>
                  ${displayActualCostUsd} / ${displayCostSavedUsd} ({displayCostStatus})
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Resolved Model">
                <Text type="code">{result.model}</Text>
              </MetadataListItem>
            </MetadataList>

            {result.toolQuarantine && (
              <Banner
                status="warning"
                title="Tool quarantine active"
                description="Indirect prompt injection detected inside tool output; tool definitions were stripped before upstream dispatch."
              />
            )}

            <Divider />

            <VStack gap={1.5}>
              <Text type="label" weight="medium">
                {result.errorMessage ? "Policy / gateway error response" : "Assistant completion"}
              </Text>
              <Card variant="muted" padding={4}>
                <Text type="code" display="block">
                  {result.errorMessage ?? (isSending && streamingContent ? streamingContent : result.content)}
                </Text>
              </Card>
              <Text type="supporting" color="secondary" hasTabularNumbers>
                Usage: {result.promptTokens} prompt · {result.completionTokens} completion tokens
                {result.traceparent ? ` · traceparent: ${result.traceparent.slice(0, 24)}...` : ""}
              </Text>
            </VStack>
          </VStack>
        </Card>
      </Grid>

      {/* Request Trace Log backed by GET /admin/traces */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <HStack gap={2} vAlign="center">
              <Heading level={4} accessibilityLevel={2}>
                Recent request traces &amp; billing ledger
              </Heading>
              <Badge
                label={isTracesLive ? "LIVE (/admin/traces)" : "STATIC SNAPSHOT"}
                variant={isTracesLive ? "success" : "neutral"}
              />
            </HStack>
            <Text type="supporting" color="secondary">
              {isTracesLive
                ? "Live immutable BillingSink ring buffer from loom-proxy."
                : "Offline reference rows; connect loom-proxy to stream live traces."}
            </Text>
          </HStack>
          <Table<SampleRequestTrace>
            data={displayedTraces}
            columns={traceColumns}
            idKey="id"
            density="compact"
            dividers="rows"
            hasHover
          />
        </VStack>
      </Card>
    </VStack>
  );
}
