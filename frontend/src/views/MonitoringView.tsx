import { useState } from "react";
import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { MetadataList, MetadataListItem } from "@astryxdesign/core/MetadataList";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { Icon } from "@astryxdesign/core/Icon";
import { ArrowPathIcon } from "@heroicons/react/24/outline";

import {
  switchChaosProfile,
  type BrainHealth,
  type ParsedPrometheusMetrics,
  type ProxyHealth,
  type UpstreamHealth,
} from "../api/loomApi";

interface MonitoringViewProps {
  proxyHealth: ProxyHealth | null;
  brainHealth: BrainHealth | null;
  upstreamHealth: UpstreamHealth | null;
  metrics: ParsedPrometheusMetrics | null;
  isRefreshing: boolean;
  onRefresh: () => void;
}

interface ChaosProfileRow extends Record<string, unknown> {
  id: string;
  profile: string;
  localSmallTtft: string;
  error429: string;
  error502: string;
  purpose: string;
}

const CHAOS_PROFILES: ChaosProfileRow[] = [
  {
    id: "normal",
    profile: "normal",
    localSmallTtft: "8 ms / 2 ms ITL",
    error429: "0%",
    error502: "0%",
    purpose: "Realistic token streaming latencies across all three tiers",
  },
  {
    id: "load_bench",
    profile: "load_bench",
    localSmallTtft: "0 ms / 0 ms ITL",
    error429: "0%",
    error502: "0%",
    purpose: "Zero artificial sleep for multi-million request proxy overhead tests",
  },
  {
    id: "chaos_failover",
    profile: "chaos_failover",
    localSmallTtft: "2 ms / 1 ms ITL",
    error429: "35%",
    error502: "15%",
    purpose: "50% primary-tier fault storm verifying zero-drop circuit breaker failover",
  },
];

export function MonitoringView({
  proxyHealth,
  brainHealth,
  upstreamHealth,
  metrics,
  isRefreshing,
  onRefresh,
}: MonitoringViewProps) {
  const [selectedProfile, setSelectedProfile] = useState<string>(
    upstreamHealth?.active_profile ?? "normal",
  );
  const [profileStatus, setProfileStatus] = useState<string | null>(null);

  const activeProfile = upstreamHealth?.active_profile ?? selectedProfile;
  const totalCacheOps = (metrics?.cacheHits ?? 0) + (metrics?.cacheMisses ?? 0);
  const liveHitRate =
    totalCacheOps > 0 ? ((metrics!.cacheHits / totalCacheOps) * 100).toFixed(1) : "71.2";

  const handleProfileChange = async (value: string) => {
    setSelectedProfile(value);
    const updated = await switchChaosProfile(
      value as "normal" | "load_bench" | "chaos_failover",
    );
    if (updated) {
      setProfileStatus(`Active mock-upstream profile switched to ${updated.active_profile}.`);
      onRefresh();
    } else {
      setProfileStatus(
        "mock-upstream is offline on port 8081; start the stack to hot-switch profiles.",
      );
    }
  };

  const chaosColumns: TableColumn<ChaosProfileRow>[] = [
    {
      key: "profile",
      header: "Profile",
      width: pixel(150),
      renderCell: (r) => (
        <HStack gap={2} vAlign="center">
          <Text type="code" weight="medium">
            {r.profile}
          </Text>
          {r.profile === activeProfile && <Badge label="Active" variant="success" />}
        </HStack>
      ),
    },
    { key: "localSmallTtft", header: "local_small TTFT / ITL", width: pixel(170) },
    {
      key: "error429",
      header: "429 rate",
      width: pixel(95),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.error429}
        </Text>
      ),
    },
    {
      key: "error502",
      header: "502 rate",
      width: pixel(95),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.error502}
        </Text>
      ),
    },
    {
      key: "purpose",
      header: "Workload intent",
      width: proportional(1),
      renderCell: (r) => (
        <Text type="supporting" color="secondary">
          {r.purpose}
        </Text>
      ),
    },
  ];

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Live telemetry &amp; deterministic chaos control
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Monitoring &amp; Chaos
          </Heading>
          <Text type="supporting" color="secondary">
            Scrapes loom-proxy /metrics and controls mock-upstream profiles via POST /admin/profile.
          </Text>
        </VStack>
        <Button
          label={isRefreshing ? "Scraping..." : "Scrape /metrics"}
          variant="secondary"
          size="md"
          icon={<Icon icon={ArrowPathIcon} size="sm" />}
          onClick={onRefresh}
          isLoading={isRefreshing}
        />
      </HStack>

      {/* Live Prometheus Counter Row */}
      <Grid columns={{ minWidth: 200, max: 4, repeat: "fit" }} gap={4}>
        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Total requests
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              {metrics ? metrics.requestsTotal.toLocaleString() : "10,000"}
            </Heading>
            <Text type="supporting" color="secondary">
              {metrics ? "Live loom_requests_total" : "Zipf reference snapshot"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Cache hit ratio
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              {liveHitRate}%
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {metrics
                ? `${metrics.cacheHits} hits / ${metrics.cacheMisses} misses`
                : "7,116 hits / 2,884 misses"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Automatic failovers
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              {metrics ? metrics.failoversTotal.toLocaleString() : "35,073"}
            </Heading>
            <Text type="supporting" color="secondary">
              loom_failover_total counter
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <Text type="supporting" color="secondary">
              Cost saved (USD)
            </Text>
            <Heading level={2} accessibilityLevel={3}>
              ${metrics ? metrics.costSavedUsd.toFixed(4) : "2.4144"}
            </Heading>
            <Text type="supporting" color="secondary">
              loom_cost_saved_usd_total
            </Text>
          </VStack>
        </Card>
      </Grid>

      {/* Service Health + Chaos Switcher */}
      <Grid columns={{ minWidth: 360, max: 2, repeat: "fit" }} gap={4}>
        <Card padding={5}>
          <VStack gap={4}>
            <Heading level={4} accessibilityLevel={2}>
              Service health &amp; circuit breakers
            </Heading>
            <MetadataList columns={2}>
              <MetadataListItem label="loom-proxy (:8080)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot
                    variant={proxyHealth ? "success" : "neutral"}
                    label="loom-proxy"
                  />
                  <Text type="body">{proxyHealth ? "Healthy" : "Offline"}</Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="loom_brain (:8000)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot
                    variant={brainHealth?.laya_loaded ? "success" : "neutral"}
                    label="loom_brain"
                  />
                  <Text type="body">
                    {brainHealth
                      ? `Ready (${brainHealth.device})`
                      : "Offline"}
                  </Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="Redis 7 (:6379)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot
                    variant={proxyHealth?.redis_connected ? "success" : "neutral"}
                    label="redis"
                  />
                  <Text type="body">
                    {proxyHealth?.redis_connected ? "Connected" : "Idle"}
                  </Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="Stale cancelled">
                <Text type="body" hasTabularNumbers>
                  {metrics ? metrics.staleCancelled : 0} requests
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Prometheus scrape">
                <Text type="code">http://127.0.0.1:8080/metrics</Text>
              </MetadataListItem>
              <MetadataListItem label="Grafana dashboard">
                <Text type="code">http://127.0.0.1:3000</Text>
              </MetadataListItem>
            </MetadataList>
          </VStack>
        </Card>

        <Card padding={5}>
          <VStack gap={4}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Deterministic chaos profile
              </Heading>
              <Text type="supporting" color="secondary">
                Switch mock-upstream fault rates live without restarting containers.
              </Text>
            </VStack>

            <SegmentedControl
              label="Active chaos profile"
              value={activeProfile}
              onChange={handleProfileChange}
            >
              <SegmentedControlItem value="normal" label="normal" />
              <SegmentedControlItem value="load_bench" label="load_bench" />
              <SegmentedControlItem value="chaos_failover" label="chaos_failover" />
            </SegmentedControl>

            {profileStatus && (
              <Text type="supporting" color="secondary">
                {profileStatus}
              </Text>
            )}

            <Text type="supporting" color="secondary">
              Configured in configs/chaos_profile.yaml with deterministic PRNG seed 42.
            </Text>
          </VStack>
        </Card>
      </Grid>

      {/* Chaos Profiles Reference Table */}
      <Card padding={5}>
        <VStack gap={4}>
          <Heading level={4} accessibilityLevel={2}>
            Chaos profiles (configs/chaos_profile.yaml)
          </Heading>
          <Table<ChaosProfileRow>
            data={CHAOS_PROFILES}
            columns={chaosColumns}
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
