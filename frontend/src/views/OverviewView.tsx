import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { Banner } from "@astryxdesign/core/Banner";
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

import type {
  AdminPolicySnapshot,
  BrainHealth,
  ProvidersHealthSnapshot,
  ProxyHealth,
  UpstreamHealth,
} from "../api/loomApi";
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
  policySnapshot: AdminPolicySnapshot | null;
  providersHealth: ProvidersHealthSnapshot | null;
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
          Static Baseline · {label}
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
  policySnapshot,
  providersHealth,
  isRefreshing,
  onRefresh,
  onNavigate,
}: OverviewViewProps) {
  const isLive = proxyHealth !== null;
  const redisUp = proxyHealth?.redis_connected ?? false;
  const activeProfile = upstreamHealth?.active_profile ?? "unreachable";

  // Prefer live GET /admin/policy rows; explicitly fall back to STATIC SNAPSHOT only when offline (LOOM-UI-001, LOOM-UI-002)
  const tierRows: TierPolicyRow[] = policySnapshot
    ? Object.entries(policySnapshot.tiers)
        .sort(([a], [b]) => a.localeCompare(b))
        .map(([tierName, cfg]) => ({
          id: tierName,
          tier: tierName,
          modelId: cfg.model_id,
          inputCost: `$${cfg.input_cost_per_1m_usd.toFixed(2)} / 1M`,
          outputCost: `$${cfg.output_cost_per_1m_usd.toFixed(2)} / 1M`,
          failoverChain: cfg.failover_chain.length ? cfg.failover_chain.join(" -> ") : "none",
          breakerState: proxyHealth?.circuit_breakers?.[tierName] ?? "closed",
        }))
    : TIER_POLICIES.map((row) => ({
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

  const liveCacheTotal =
    (providersHealth?.cache_hits_total ?? 0) + (providersHealth?.cache_misses_total ?? 0);
  const liveCacheHitPct =
    liveCacheTotal > 0
      ? `${(((providersHealth?.cache_hits_total ?? 0) / liveCacheTotal) * 100).toFixed(1)}%`
      : "0.0%";

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Gateway overview
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Loom Inference Gateway
          </Heading>
          <Text type="supporting" color="secondary">
            Rust data plane, L1/L2 BLAKE3 hierarchical prefix cache, multi-provider failover, and Fast-First calibrated cascade.
          </Text>
        </VStack>
        <HStack gap={2} vAlign="center">
          <Button
            label={isRefreshing ? "Refreshing" : "Refresh live state"}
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

      {!isLive && (
        <Banner
          status="info"
          title="Proxy offline — showing static reference snapshots where labeled"
          description="Start loom-proxy (:8080) or enter your Bearer API key in the sidebar to inspect live endpoints, spend ledger, and policy state."
        />
      )}

      {/* Live Plane Status Strip */}
      <Card padding={4}>
        <HStack hAlign="between" vAlign="center" wrap="wrap" gap={4}>
          <VStack gap={1}>
            <HStack gap={2} vAlign="center">
              <Text type="supporting" color="secondary">
                Data plane endpoint
              </Text>
              <Badge
                label={isLive ? "LIVE" : "OFFLINE"}
                variant={isLive ? "success" : "warning"}
              />
            </HStack>
            <Heading level={4} accessibilityLevel={2}>
              POST /v1/chat/completions · /v1/responses · /v1/embeddings
            </Heading>
            <Text type="supporting" color="secondary">
              OpenAI-compatible gateway with atomic ArcSwap hot-reload, single-flight coalescing, and W3C traceparent.
            </Text>
          </VStack>

          <HStack gap={6} wrap="wrap" vAlign="center">
            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Redis L2 cache
              </Text>
              <HStack gap={1.5} vAlign="center">
                <StatusDot
                  variant={isLive ? (redisUp ? "success" : "warning") : "neutral"}
                  label="Redis status"
                />
                <Text type="body" weight="semibold">
                  {isLive ? (redisUp ? "Connected" : "L1-only fail-open") : "Offline"}
                </Text>
              </HStack>
            </VStack>

            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Decision cascade
              </Text>
              <Text type="body" weight="semibold">
                {brainHealth
                  ? `${brainHealth.routing_mode ?? "fast_first"} (${brainHealth.device})`
                  : "Offline"}
              </Text>
            </VStack>

            <VStack gap={0.5}>
              <Text type="supporting" color="secondary">
                Mock upstream
              </Text>
              <Text type="code" weight="medium">
                {activeProfile}
              </Text>
            </VStack>

            <Button
              label="Governance"
              variant="ghost"
              size="sm"
              onClick={() => onNavigate("monitoring")}
            />
          </HStack>
        </HStack>
      </Card>

      {/* Live Runtime KPIs vs Explicitly Badged Static Snapshots (LOOM-UI-001) */}
      <Grid columns={{ minWidth: 210, max: 4, repeat: "fit" }} gap={4}>
        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                {providersHealth ? "Live measured spend" : "Peak cached RPS"}
              </Text>
              <Badge
                label={providersHealth ? "LIVE" : "STATIC SNAPSHOT"}
                variant={providersHealth ? "success" : "neutral"}
              />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {providersHealth
                ? `$${providersHealth.actual_spend_usd_total.toFixed(4)}`
                : "21,087 RPS"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {providersHealth
                ? `Decision: $${providersHealth.decision_plane_cost_usd_total.toFixed(4)} · Retry: $${providersHealth.retry_wasted_usd_total.toFixed(4)}`
                : "2,000,000 reqs · 22.29 MB peak RSS"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                {providersHealth ? "Live net savings" : "OOD INT8 accuracy"}
              </Text>
              <Badge
                label={providersHealth ? "LIVE" : "STATIC SNAPSHOT"}
                variant={providersHealth ? "success" : "neutral"}
              />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {providersHealth
                ? `$${providersHealth.net_cost_saved_usd_total.toFixed(4)}`
                : "95.33%"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {providersHealth
                ? "Counterfactual savings minus decision & retry cost"
                : "0.0% severe under-routing · 0.89 ms CPU p95"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                {providersHealth ? "Live cache hit rate" : "Zipf cache hit rate"}
              </Text>
              <Badge
                label={providersHealth ? "LIVE" : "STATIC SNAPSHOT"}
                variant={providersHealth ? "success" : "neutral"}
              />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {providersHealth ? liveCacheHitPct : "71.16%"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {providersHealth
                ? `L1: ${providersHealth.l1_cache_hits_total} · Prefix: ${providersHealth.prefix_cache_hits_total} · Coalesced: ${providersHealth.singleflight_coalesced_total}`
                : "0.845 ms p50 proxy overhead (baseline)"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                {providersHealth ? "Active endpoints" : "Chaos failover drops"}
              </Text>
              <Badge
                label={providersHealth ? "LIVE" : "STATIC SNAPSHOT"}
                variant={providersHealth ? "success" : "neutral"}
              />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {providersHealth ? `${providersHealth.endpoints.length} healthy` : "0 / 50,000"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {providersHealth
                ? `KV affinity hits: ${providersHealth.kv_affinity_hits_total}`
                : "35,073 failovers under 50% simulated faults"}
            </Text>
          </VStack>
        </Card>
      </Grid>

      {/* Static Reference Charts — Explicitly Badged STATIC SNAPSHOT */}
      <Grid columns={{ minWidth: 380, max: 2, repeat: "fit" }} gap={4}>
        <Card padding={5}>
          <VStack gap={4}>
            <HStack hAlign="between" vAlign="center">
              <VStack gap={0.5}>
                <HStack gap={2} vAlign="center">
                  <Heading level={4} accessibilityLevel={2}>
                    Suite A latency percentiles
                  </Heading>
                  <Badge label="STATIC SNAPSHOT" variant="neutral" />
                </HStack>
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
              <HStack gap={2} vAlign="center">
                <Heading level={4} accessibilityLevel={2}>
                  Unit economics per 1M requests
                </Heading>
                <Badge label="STATIC SNAPSHOT" variant="neutral" />
              </HStack>
              <Text type="supporting" color="secondary">
                Blended inference cost vs. $6,250.00 always-frontier baseline.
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

      {/* Bottom Table: Active Routing Policy (Live GET /admin/policy when connected) */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <VStack gap={0.5}>
              <HStack gap={2} vAlign="center">
                <Heading level={4} accessibilityLevel={2}>
                  Routing policy &amp; tier circuit breakers
                </Heading>
                <Badge
                  label={policySnapshot ? `LIVE v${policySnapshot.version}` : "STATIC SNAPSHOT"}
                  variant={policySnapshot ? "success" : "neutral"}
                />
              </HStack>
              <Text type="supporting" color="secondary">
                {policySnapshot
                  ? `Loaded live from GET /admin/policy · baseline tier: ${policySnapshot.baseline_tier}`
                  : "Offline fallback from configs/routing_policy.yaml."}
              </Text>
            </VStack>
            <Text type="supporting" color="secondary">
              {tierRows.length} configured tiers
            </Text>
          </HStack>

          <Table<TierPolicyRow>
            data={tierRows}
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
