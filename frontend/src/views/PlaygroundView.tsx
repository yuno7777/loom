import { useState } from "react";
import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { TextArea } from "@astryxdesign/core/TextArea";
import { TextInput } from "@astryxdesign/core/TextInput";
import { Switch } from "@astryxdesign/core/Switch";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { MetadataList, MetadataListItem } from "@astryxdesign/core/MetadataList";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { Divider } from "@astryxdesign/core/Divider";
import { Icon } from "@astryxdesign/core/Icon";
import { PlayIcon, ArrowPathIcon } from "@heroicons/react/24/outline";

import { sendChatCompletion, type PlaygroundResult } from "../api/loomApi";
import {
  INITIAL_TRACE_HISTORY,
  PLAYGROUND_PRESETS,
  type SampleRequestTrace,
} from "../data/benchmarks";

const DEFAULT_RESULT: PlaygroundResult = {
  status: 200,
  content: "[mock-upstream:local_small] Deterministic response for: What is the capital of Japan?",
  model: "loom-local-small-8b",
  cache: "HIT",
  tier: "local_small",
  decisionSource: "cache",
  latencyMs: "0.788",
  costSavedUsd: "0.000278",
  promptTokens: 8,
  completionTokens: 16,
};

export function PlaygroundView() {
  const [prompt, setPrompt] = useState(PLAYGROUND_PRESETS[0].prompt);
  const [stream, setStream] = useState(false);
  const [cacheBypass, setCacheBypass] = useState(false);
  const [forceStatus, setForceStatus] = useState<"none" | "429" | "502">("none");
  const [sessionId, setSessionId] = useState("console-session-01");
  const [isSending, setIsSending] = useState(false);
  const [result, setResult] = useState<PlaygroundResult>(DEFAULT_RESULT);
  const [traces, setTraces] = useState<SampleRequestTrace[]>(INITIAL_TRACE_HISTORY);
  const [notice, setNotice] = useState<string | null>(null);

  const handleSend = async () => {
    if (!prompt.trim()) return;
    setIsSending(true);
    setNotice(null);
    try {
      const res = await sendChatCompletion({
        prompt,
        stream,
        cacheBypass,
        forceStatus,
        sessionId,
      });
      setResult(res);
      const now = new Date().toLocaleTimeString([], {
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
      });
      setTraces((prev) => [
        {
          id: `live-${Date.now()}`,
          timestamp: now,
          promptPreview: prompt.slice(0, 56),
          status: res.status,
          tier: res.tier,
          cache: res.cache,
          decisionSource: res.decisionSource,
          latencyMs: `${res.latencyMs} ms`,
          costSavedUsd: `$${res.costSavedUsd}`,
        },
        ...prev.slice(0, 7),
      ]);
    } catch {
      setNotice(
        "Unable to reach loom-proxy on http://127.0.0.1:8080. Start the Loom stack to send live requests.",
      );
    } finally {
      setIsSending(false);
    }
  };

  const traceColumns: TableColumn<SampleRequestTrace>[] = [
    { key: "timestamp", header: "Event", width: pixel(165) },
    { key: "promptPreview", header: "Prompt", width: proportional(1) },
    {
      key: "tier",
      header: "Tier",
      width: pixel(180),
      renderCell: (r) => <Text type="code">{r.tier}</Text>,
    },
    {
      key: "cache",
      header: "Cache",
      width: pixel(90),
      renderCell: (r) => (
        <Badge
          label={r.cache}
          variant={r.cache === "HIT" ? "success" : r.cache === "BYPASS" ? "warning" : "neutral"}
        />
      ),
    },
    {
      key: "decisionSource",
      header: "Source",
      width: pixel(140),
      renderCell: (r) => (
        <Text type="supporting" color="secondary">
          {r.decisionSource}
        </Text>
      ),
    },
    {
      key: "latencyMs",
      header: "Overhead",
      width: pixel(110),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.latencyMs}
        </Text>
      ),
    },
    {
      key: "costSavedUsd",
      header: "Saved",
      width: pixel(100),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.costSavedUsd}
        </Text>
      ),
    },
  ];

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Interactive routing workbench
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Routing Playground
          </Heading>
          <Text type="supporting" color="secondary">
            Send prompts through POST /v1/chat/completions and inspect live X-Loom-* routing, caching, and failover headers.
          </Text>
        </VStack>
        <HStack gap={2}>
          <Button
            label="Reset defaults"
            variant="secondary"
            size="md"
            icon={<Icon icon={ArrowPathIcon} size="sm" />}
            onClick={() => {
              setPrompt(PLAYGROUND_PRESETS[0].prompt);
              setStream(false);
              setCacheBypass(false);
              setForceStatus("none");
              setSessionId("console-session-01");
              setNotice(null);
            }}
          />
          <Button
            label={isSending ? "Routing..." : "Send request"}
            variant="primary"
            size="md"
            icon={<Icon icon={PlayIcon} size="sm" />}
            onClick={handleSend}
            isLoading={isSending}
          />
        </HStack>
      </HStack>

      <Grid columns={{ minWidth: 380, max: 2, repeat: "fit" }} gap={4}>
        {/* Left: Request Composer */}
        <Card padding={5}>
          <VStack gap={4}>
            <VStack gap={1}>
              <Heading level={4} accessibilityLevel={2}>
                Request payload
              </Heading>
              <Text type="supporting" color="secondary">
                Choose a preset or enter a custom prompt to test Tier 1 Laya, Tier 2 escalation, or safety blocking.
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
                label="Stream SSE tokens"
                description="Sets stream: true"
                value={stream}
                onChange={setStream}
              />
              <Switch
                label="Bypass Redis cache"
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

            {notice && (
              <Text type="supporting" color="secondary">
                {notice}
              </Text>
            )}
          </VStack>
        </Card>

        {/* Right: Response & 5 X-Loom-* Receipt Headers */}
        <Card padding={5}>
          <VStack gap={4}>
            <HStack hAlign="between" vAlign="center">
              <Heading level={4} accessibilityLevel={2}>
                Routing receipt &amp; response
              </Heading>
              <Badge
                label={`HTTP ${result.status}`}
                variant={result.status === 200 ? "success" : "error"}
              />
            </HStack>

            <MetadataList columns={2}>
              <MetadataListItem label="X-Loom-Cache">
                <Badge
                  label={result.cache}
                  variant={
                    result.cache === "HIT"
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
              <MetadataListItem label="X-Loom-Decision-Source">
                <Text type="code">{result.decisionSource}</Text>
              </MetadataListItem>
              <MetadataListItem label="X-Loom-Latency-Ms">
                <Text type="body" weight="semibold" hasTabularNumbers>
                  {result.latencyMs} ms
                </Text>
              </MetadataListItem>
              <MetadataListItem label="X-Loom-Cost-Saved-Usd">
                <Text type="body" weight="semibold" hasTabularNumbers>
                  ${result.costSavedUsd}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Resolved Model">
                <Text type="code">{result.model}</Text>
              </MetadataListItem>
            </MetadataList>

            <Divider />

            <VStack gap={1.5}>
              <Text type="label" weight="medium">
                {result.errorMessage ? "Policy block response" : "Assistant completion"}
              </Text>
              <Card variant="muted" padding={4}>
                <Text type="code" display="block">
                  {result.errorMessage ?? result.content}
                </Text>
              </Card>
              <Text type="supporting" color="secondary" hasTabularNumbers>
                Usage: {result.promptTokens} prompt tokens · {result.completionTokens} completion tokens
              </Text>
            </VStack>
          </VStack>
        </Card>
      </Grid>

      {/* Request Trace Log */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <Heading level={4} accessibilityLevel={2}>
              Recent request traces
            </Heading>
            <Text type="supporting" color="secondary">
              Initialized from Phase 4 E2E verification log; live requests prepend automatically.
            </Text>
          </HStack>
          <Table<SampleRequestTrace>
            data={traces}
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
