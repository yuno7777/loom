import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { ProgressBar } from "@astryxdesign/core/ProgressBar";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { Icon } from "@astryxdesign/core/Icon";
import { ArrowPathIcon, PlayIcon } from "@heroicons/react/24/outline";
import {
  BarChart,
  Bar,
  XAxis,
  YAxis,
  CartesianGrid,
  Tooltip,
  ResponsiveContainer,
} from "recharts";

import type { BrainHealth, ProxyHealth, UpstreamHealth } from "../api/loomApi";
import {
  COST_COMPARISON_DATA,
  LATENCY_PERCENTILE_DATA,
  TIER_POLICIES,
  type TierPolicyRow,
} from "../data/benchmarks";

interface OverviewViewProps {
  proxyHealth: ProxyHealth | null;
  brainHealth: BrainHealth | null;
  upstreamHealth: UpstreamHealth | null;
  isRefreshing: boolean;
  onRefresh: () => void;
  onNavigate: (tab: "overview" | "playground" | "benchmarks" | "monitoring") => void;
}

function breakerVariant(state: string): "success" | "error" | "warning" {
  if (state === "open") return "error";
  if (state === "half_open") return "warning";
  return "success";
}

function LatencyTooltip({
  active,
  payload,
  label,
}: {
  active?: boolean;
  payload?: Array<{ value: number }>;
  label?: string;
}) {
  if (!active || !payload?.length) return null;
  return (
    <Card padding={3}>
      <VStack gap={1}>
        <Text type="supporting" color="secondary">
          Suite A · {label}
        </Text>
        <Text type="body" weight="semibold" hasTabularNumbers>
          {payload[0].value.toFixed(2)} ms
        </Text>
      </VStack>
    </Card>
  );
}

export function OverviewView({
  proxyHealth,
  brainHealth,
  upstreamHealth,
  isRefreshing,
  onRefresh,
  onNavigate,
}: OverviewViewProps) {
  const isLive = proxyHealth !== null;
  const redisUp = proxyHealth?.redis_connected ?? false;
  const activeProfile = upstreamHealth?.active_profile ?? "normal";

  const liveTierRows: TierPolicyRow[] = TIER_POLICIES.map((row) => ({
    ...row,
    breakerState: proxyHealth?.circuit_breakers?.[row.tier] ?? row.breakerState,
  }));

  const tierColumns: TableColumn<TierPolicyRow>[] = [
    {
      key: "tier",
      header: "Tier",
      width: pixel(170),
      renderCell: (row) => (
        <Text type="code" weight="medium">
          {row.tier}
        </Text>
      ),
    },
    {
      key: "modelId",
      header: "Model ID",
      width: proportional(1),
      renderCell: (row) => <Text type="body">{row.modelId}</Text>,
    },
    {
      key: "inputCost",
      header: "Input / Output",
      width: pixel(180),
      renderCell: (row) => (
        <Text type="supporting" color="secondary" hasTabularNumbers>
          {row.inputCost} · {row.outputCost}
        </Text>
      ),
    },
    {
      key: "failoverChain",
      header: "Failover chain",
      width: proportional(1),
      renderCell: (row) => (
        <Text type="supporting" color="secondary">
          {row.failoverChain}
        </Text>
      ),
    },
    {
      key: "breakerState",
      header: "Circuit breaker",
      width: pixel(140),
      renderCell: (row) => (
        <HStack gap={2} vAlign="center">
          <StatusDot
            variant={breakerVariant(row.breakerState)}
            label={row.breakerState}
          />
          <Text type="supporting">{row.breakerState}</Text>
        </HStack>
      ),
    },
  ];

  return (
    <VStack gap={5}>
      {/* Page Header */}
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Router overview
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Loom Inference Router
          </Heading>
          <Text type="supporting" color="secondary">
            Rust data plane, Redis blake3 prefix cache, and 3-tier Python decision cascade.
          </Text>
        </VStack>
        <HStack gap={2} vAlign="center">
          <Button
            label={isRefreshing ? "Refreshing" : "Refresh status"}
            variant="secondary"
            size="md"
            icon={<Icon icon={ArrowPathIcon} size="sm" />}
            onClick={onRefresh}
            isLoading={isRefreshing}
          />
          <Button
            label="Open playground"
            variant="primary"
            size="md"
            icon={<Icon icon={PlayIcon} size="sm" />}
            onClick={() => onNavigate("playground")}
          />
        </HStack>
      </HStack>

      {/* Live Plane Status Strip */}
      <Card padding={4}>
        <HStack hAlign="between" vAlign="center" wrap="wrap" gap={4}>
          <VStack gap={1}>
            <HStack gap={2} vAlign="center">
              <Text type="supporting" color="secondary">
                Data plane endpoint
              </Text>
              <Badge
                label={isLive ? "Live" : "Snapshot"}
                variant={isLive ? "success" : "neutral"}
              />
            </HStack>
            <Heading level={4} accessibilityLevel={2}>
              POST /v1/chat/completions
            </Heading>
            <Text type="supporting" color="secondary">
              OpenAI-compatible HTTP and SSE proxy listening on port 8080 with X-Loom-* telemetry headers.
            </Text>
          </VStack>

          <HStack gap={6} wrap="wrap" vAlign="center">
            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Redis cache
              </Text>
              <HStack gap={1.5} vAlign="center">
                <StatusDot
                  variant={isLive ? (redisUp ? "success" : "warning") : "success"}
                  label="Redis status"
                />
                <Text type="body" weight="semibold">
                  {isLive ? (redisUp ? "Connected" : "Fail-open") : "Redis 7"}
                </Text>
              </HStack>
            </VStack>

            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Decision cascade
              </Text>
              <Text type="body" weight="semibold">
                {brainHealth
                  ? brainHealth.gemini_configured
                    ? "Laya + Gemini 1"
                    : `Laya (${brainHealth.device}) + Offline`
                  : "Laya 421M + Cascade"}
              </Text>
            </VStack>

            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Upstream profile
              </Text>
              <Text type="code" weight="medium">
                {activeProfile}
              </Text>
            </VStack>

            <Button
              label="Monitoring"
              variant="ghost"
              size="sm"
              onClick={() => onNavigate("monitoring")}
            />
          </HStack>
        </HStack>
      </Card>

      {/* 4 Measured Headline KPI Cards */}
      <Grid columns={{ minWidth: 210, max: 4, repeat: "fit" }} gap={4}>
        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Peak throughput
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              21,087 RPS
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              2,000,000 reqs · 22.29 MB peak RSS
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Cost reduction
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              75.48%
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              $1,532.73 vs $6,250 / 1M reqs
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Zipf cache hit rate
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              71.16%
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              0.845 ms p50 proxy overhead
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Chaos failover drops
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              0 / 50,000
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              35,073 failovers under 50% faults
            </Text>
          </VStack>
        </Card>
      </Grid>

      {/* Middle 2-Column Row: Latency Distribution + Unit Economics */}
      <Grid columns={{ minWidth: 380, max: 2, repeat: "fit" }} gap={4}>
        <Card padding={5}>
          <VStack gap={4}>
            <HStack hAlign="between" vAlign="center">
              <VStack gap={0.5}>
                <Heading level={4} accessibilityLevel={2}>
                  Suite A latency percentiles
                </Heading>
                <Text type="supporting" color="secondary">
                  2,000,000 cached HTTP requests at concurrency 256 (milliseconds).
                </Text>
              </VStack>
              <Button
                label="Benchmarks"
                variant="ghost"
                size="sm"
                onClick={() => onNavigate("benchmarks")}
              />
            </HStack>

            <ResponsiveContainer width="100%" height={200}>
              <BarChart
                data={LATENCY_PERCENTILE_DATA}
                margin={{ top: 6, right: 8, left: 0, bottom: 0 }}
              >
                <CartesianGrid
                  horizontal
                  vertical={false}
                  stroke="var(--color-border)"
                />
                <XAxis
                  dataKey="percentile"
                  tick={{
                    fontSize: "var(--font-size-sm)",
                    fill: "var(--color-text-secondary)",
                  }}
                  axisLine={false}
                  tickLine={false}
                />
                <YAxis
                  tick={{
                    fontSize: "var(--font-size-sm)",
                    fill: "var(--color-text-secondary)",
                  }}
                  axisLine={false}
                  tickLine={false}
                  width={36}
                />
                <Tooltip content={<LatencyTooltip />} />
                <Bar
                  dataKey="ms"
                  fill="var(--color-data-categorical-blue)"
                  radius={[4, 4, 0, 0]}
                  isAnimationActive={false}
                />
              </BarChart>
            </ResponsiveContainer>
          </VStack>
        </Card>

        <Card padding={5}>
          <VStack gap={4}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Unit economics per 1M requests
              </Heading>
              <Text type="supporting" color="secondary">
                Measured on 120-prompt loom_eval suite (500 input / 250 output tokens).
              </Text>
            </VStack>

            <VStack gap={4}>
              {COST_COMPARISON_DATA.map((item) => {
                const savedPct = ((6250 - item.costUsd) / 6250) * 100;
                return (
                  <VStack key={item.strategy} gap={1.5}>
                    <HStack hAlign="between" vAlign="center">
                      <Text type="body" weight="medium">
                        {item.strategy}
                      </Text>
                      <Text type="body" weight="semibold" hasTabularNumbers>
                        ${item.costUsd.toLocaleString("en-US", { minimumFractionDigits: 2 })}
                      </Text>
                    </HStack>
                    <ProgressBar
                      value={item.costUsd}
                      max={6250}
                      label={item.strategy}
                      isLabelHidden
                    />
                    <Text type="supporting" color="secondary" hasTabularNumbers>
                      {savedPct === 0
                        ? "Always frontier_reasoning baseline ($5 / $15 per 1M tokens)"
                        : `${savedPct.toFixed(2)}% cost reduction vs. frontier baseline`}
                    </Text>
                  </VStack>
                );
              })}
            </VStack>
          </VStack>
        </Card>
      </Grid>

      {/* Bottom Table: Active Routing Tiers & Circuit Breakers */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Routing policy &amp; tier circuit breakers
              </Heading>
              <Text type="supporting" color="secondary">
                Loaded from configs/routing_policy.yaml · failure threshold 5, recovery 15,000 ms.
              </Text>
            </VStack>
            <Text type="supporting" color="secondary">
              3 configured tiers
            </Text>
          </HStack>

          <Table<TierPolicyRow>
            data={liveTierRows}
            columns={tierColumns}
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
