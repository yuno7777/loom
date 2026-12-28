import { useState } from "react";
import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Button } from "@astryxdesign/core/Button";
import { Badge } from "@astryxdesign/core/Badge";
import { Banner } from "@astryxdesign/core/Banner";
import { AlertDialog } from "@astryxdesign/core/AlertDialog";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { TextArea } from "@astryxdesign/core/TextArea";
import { TextInput } from "@astryxdesign/core/TextInput";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { MetadataList, MetadataListItem } from "@astryxdesign/core/MetadataList";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import { Icon } from "@astryxdesign/core/Icon";
import { ArrowPathIcon, CheckCircleIcon, KeyIcon } from "@heroicons/react/24/outline";

import {
  reloadPolicyYaml,
  revokeAdminKey,
  rotateAdminKey,
  switchChaosProfile,
  validatePolicyYaml,
  type AdminKeysSnapshot,
  type BrainHealth,
  type ParsedPrometheusMetrics,
  type PolicyHistorySnapshot,
  type PolicyRevisionRecord,
  type PolicyValidationResult,
  type ProviderEndpointHealth,
  type ProvidersHealthSnapshot,
  type ProxyHealth,
  type ResearchStatsSnapshot,
  type SanitizedKeyView,
  type UpstreamHealth,
} from "../api/loomApi";

interface MonitoringViewProps {
  apiKey: string;
  proxyHealth: ProxyHealth | null;
  brainHealth: BrainHealth | null;
  upstreamHealth: UpstreamHealth | null;
  metrics: ParsedPrometheusMetrics | null;
  providersHealth: ProvidersHealthSnapshot | null;
  researchStats: ResearchStatsSnapshot | null;
  adminKeys: AdminKeysSnapshot | null;
  policyHistory: PolicyHistorySnapshot | null;
  isRefreshing: boolean;
  onRefresh: () => void;
}

interface EndpointRow extends Record<string, unknown> {
  id: string;
  tier: string;
  provider: string;
  url: string;
  region: string;
  circuitState: string;
  ewmaTtftMs: string;
  inflight: number;
  gpuKvUsage: string;
}

interface KeyRow extends Record<string, unknown> {
  id: string;
  keyId: string;
  tenantId: string;
  role: string;
  budget: string;
  rpm: string;
  status: string;
  revoked: boolean;
}

interface RevisionRow extends Record<string, unknown> {
  id: string;
  version: string;
  actor: string;
  createdAt: string;
  preview: string;
}

const SAMPLE_POLICY_YAML = `version: "2.0"
baseline_tier: frontier_reasoning
cascade:
  local_confidence_threshold: 0.85
  block_on_prompt_injection: true
  injection_probability_threshold: 0.70
  degraded_security_mode: balanced_prod
  brain_timeout_ms: 5000
  safe_default_tier: local_medium
cache:
  enabled: true
  ttl_seconds: 3600
  prefix_window_messages: 4
  bypass_header: X-Loom-Cache-Bypass
circuit_breaker:
  failure_threshold: 5
  recovery_timeout_ms: 15000
  half_open_max_probes: 2
tiers:
  local_small:
    model_id: loom-local-small-8b
    upstream_url: http://mock-upstream:8081/v1/chat/completions
    input_cost_per_1m_usd: 0.05
    output_cost_per_1m_usd: 0.10
    failover_chain: ["local_medium", "frontier_reasoning"]
  local_medium:
    model_id: loom-local-medium-32b
    upstream_url: http://mock-upstream:8081/v1/chat/completions
    input_cost_per_1m_usd: 0.25
    output_cost_per_1m_usd: 0.60
    failover_chain: ["frontier_reasoning", "local_small"]
  frontier_reasoning:
    model_id: loom-frontier-reasoning
    upstream_url: http://mock-upstream:8081/v1/chat/completions
    input_cost_per_1m_usd: 5.00
    output_cost_per_1m_usd: 15.00
    failover_chain: ["local_medium"]
`;

export function MonitoringView({
  apiKey,
  proxyHealth,
  brainHealth,
  upstreamHealth,
  metrics,
  providersHealth,
  researchStats,
  adminKeys,
  policyHistory,
  isRefreshing,
  onRefresh,
}: MonitoringViewProps) {
  const [pendingProfile, setPendingProfile] = useState<
    "normal" | "load_bench" | "chaos_failover" | null
  >(null);
  const [profileStatus, setProfileStatus] = useState<string | null>(null);
  const [policyYaml, setPolicyYaml] = useState<string>(SAMPLE_POLICY_YAML);
  const [validationResult, setValidationResult] = useState<PolicyValidationResult | null>(null);
  const [reloadNotice, setReloadNotice] = useState<string | null>(null);
  const [isReloadConfirmOpen, setIsReloadConfirmOpen] = useState(false);

  // Virtual API key provisioning & revocation state (LOOM-V4-010)
  const [newKeyId, setNewKeyId] = useState("");
  const [newTenantId, setNewTenantId] = useState("");
  const [newKeyRole, setNewKeyRole] = useState<"inference" | "metrics" | "admin">("inference");
  const [newKeySecret, setNewKeySecret] = useState("");
  const [newKeyBudget, setNewKeyBudget] = useState("");
  const [newKeyRpm, setNewKeyRpm] = useState("");
  const [keyNotice, setKeyNotice] = useState<string | null>(null);
  const [pendingRevokeKeyId, setPendingRevokeKeyId] = useState<string | null>(null);

  const isLive = metrics !== null || providersHealth !== null;
  const activeProfile = upstreamHealth?.active_profile ?? "normal";

  const cacheHits = providersHealth?.cache_hits_total ?? metrics?.cacheHits ?? 0;
  const cacheMisses = providersHealth?.cache_misses_total ?? metrics?.cacheMisses ?? 0;
  const totalCacheOps = cacheHits + cacheMisses;
  const liveHitRate = totalCacheOps > 0 ? `${((cacheHits / totalCacheOps) * 100).toFixed(1)}%` : "—";

  const confirmProfileSwitch = async () => {
    if (!pendingProfile) return;
    const updated = await switchChaosProfile(pendingProfile);
    if (updated) {
      setProfileStatus(`Active mock-upstream profile switched to ${updated.active_profile}.`);
      onRefresh();
    } else {
      setProfileStatus("Failed to update mock-upstream chaos profile.");
    }
    setPendingProfile(null);
  };

  const handleValidateYaml = async () => {
    setReloadNotice(null);
    const res = await validatePolicyYaml(policyYaml, apiKey);
    if (res) {
      setValidationResult(res);
    } else {
      setReloadNotice("Validation requires loom-proxy (:8080) and Metrics/Admin auth if enabled.");
    }
  };

  const handleConfirmReload = async () => {
    setIsReloadConfirmOpen(false);
    const res = await reloadPolicyYaml(policyYaml, apiKey);
    if (!res) {
      setReloadNotice("Hot reload failed: loom-proxy unreachable or unauthorized (Admin key required).");
      return;
    }
    if (res.status === "reloaded") {
      setReloadNotice(
        `Atomically hot-reloaded routing policy v${res.version} (total reloads: ${res.reload_count}).`,
      );
      onRefresh();
    } else {
      setReloadNotice(`Reload rejected (active policy preserved): ${res.error ?? "invalid schema"}`);
    }
  };

  const handleProvisionKey = async () => {
    setKeyNotice(null);
    if (!newKeyId.trim() || !newTenantId.trim() || !newKeySecret.trim()) {
      setKeyNotice("Key ID, Tenant ID, and Secret (or sha256:<64-hex>) are required.");
      return;
    }
    const parsedBudget = newKeyBudget.trim() ? Number.parseFloat(newKeyBudget) : undefined;
    const parsedRpm = newKeyRpm.trim() ? Number.parseInt(newKeyRpm, 10) : undefined;
    const res = await rotateAdminKey(
      {
        new_key_id: newKeyId.trim(),
        tenant_id: newTenantId.trim(),
        role: newKeyRole,
        secret_or_sha256: newKeySecret.trim(),
        max_budget_usd: parsedBudget && !Number.isNaN(parsedBudget) ? parsedBudget : undefined,
        rate_limit_rpm: parsedRpm && !Number.isNaN(parsedRpm) ? parsedRpm : undefined,
      },
      apiKey,
    );
    if (!res) {
      setKeyNotice("Key provisioning failed: loom-proxy unreachable or Admin key required.");
      return;
    }
    if (res.status === "rotated") {
      setKeyNotice(`Provisioned virtual key "${res.new_key_id}" (SHA-256 stored only).`);
      setNewKeyId("");
      setNewTenantId("");
      setNewKeySecret("");
      setNewKeyBudget("");
      setNewKeyRpm("");
      onRefresh();
    } else {
      setKeyNotice(`Provisioning rejected: ${res.error?.message ?? "invalid request"}`);
    }
  };

  const handleConfirmRevokeKey = async () => {
    if (!pendingRevokeKeyId) return;
    const targetId = pendingRevokeKeyId;
    setPendingRevokeKeyId(null);
    const res = await revokeAdminKey(targetId, apiKey);
    if (res?.revoked) {
      setKeyNotice(`Revoked virtual key "${targetId}" immediately.`);
      onRefresh();
    } else {
      setKeyNotice(`Failed to revoke key "${targetId}" (Admin auth required or key not found).`);
    }
  };

  const keyRows: KeyRow[] = (adminKeys?.keys ?? []).map((k: SanitizedKeyView) => ({
    id: k.key_id,
    keyId: k.key_id,
    tenantId: k.tenant_id,
    role: k.role,
    budget: k.max_budget_usd !== null ? `$${k.max_budget_usd.toFixed(2)}` : "Unlimited",
    rpm: k.rate_limit_rpm !== null ? `${k.rate_limit_rpm}/min` : "Default",
    status: k.revoked ? "revoked" : k.expired ? "expired" : "active",
    revoked: k.revoked,
  }));

  const keyColumns: TableColumn<KeyRow>[] = [
    {
      key: "keyId",
      header: "Key ID",
      width: pixel(170),
      renderCell: (r) => <Text type="code">{r.keyId}</Text>,
    },
    { key: "tenantId", header: "Tenant", width: pixel(130) },
    {
      key: "role",
      header: "Role",
      width: pixel(105),
      renderCell: (r) => <Badge label={r.role} variant={r.role === "admin" ? "warning" : "neutral"} />,
    },
    {
      key: "budget",
      header: "Max Budget",
      width: pixel(110),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.budget}
        </Text>
      ),
    },
    {
      key: "rpm",
      header: "RPM Cap",
      width: pixel(100),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.rpm}
        </Text>
      ),
    },
    {
      key: "status",
      header: "Status",
      width: pixel(110),
      renderCell: (r) => (
        <HStack gap={1.5} vAlign="center">
          <StatusDot
            variant={r.status === "active" ? "success" : r.status === "expired" ? "warning" : "error"}
            label={r.status}
          />
          <Text type="supporting">{r.status}</Text>
        </HStack>
      ),
    },
    {
      key: "revoked",
      header: "Action",
      width: proportional(1),
      renderCell: (r) =>
        r.revoked ? (
          <Text type="supporting" color="secondary">
            Revoked
          </Text>
        ) : (
          <Button
            label="Revoke"
            variant="secondary"
            size="sm"
            onClick={() => setPendingRevokeKeyId(r.keyId)}
          />
        ),
    },
  ];

  const revisionRows: RevisionRow[] = (policyHistory?.revisions ?? []).map(
    (rev: PolicyRevisionRecord) => ({
      id: `${rev.id}`,
      version: rev.version,
      actor: rev.actor,
      createdAt: new Date(rev.created_at_unix * 1000).toISOString(),
      preview: rev.yaml_preview.replace(/\s+/g, " ").slice(0, 96),
    }),
  );

  const revisionColumns: TableColumn<RevisionRow>[] = [
    {
      key: "version",
      header: "Version",
      width: pixel(110),
      renderCell: (r) => <Badge label={`v${r.version}`} variant="neutral" />,
    },
    {
      key: "actor",
      header: "Actor",
      width: pixel(140),
      renderCell: (r) => <Text type="code">{r.actor}</Text>,
    },
    {
      key: "createdAt",
      header: "Timestamp (UTC)",
      width: pixel(210),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.createdAt}
        </Text>
      ),
    },
    { key: "preview", header: "Policy Preview", width: proportional(1) },
  ];

  const endpointRows: EndpointRow[] = (providersHealth?.endpoints ?? []).map(
    (ep: ProviderEndpointHealth, idx: number) => ({
      id: `${ep.tier}-${ep.url}-${idx}`,
      tier: ep.tier,
      provider: ep.provider,
      url: ep.url,
      region: ep.region ?? "default",
      circuitState: ep.circuit_state,
      ewmaTtftMs: `${ep.ewma_ttft_ms.toFixed(1)} ms`,
      inflight: ep.inflight,
      gpuKvUsage:
        ep.gpu_kv_cache_usage !== null
          ? `${(ep.gpu_kv_cache_usage * 100).toFixed(1)}%${ep.gpu_saturated ? " (SATURATED)" : ""}`
          : "N/A",
    }),
  );

  const endpointColumns: TableColumn<EndpointRow>[] = [
    {
      key: "tier",
      header: "Tier",
      width: pixel(200),
      renderCell: (r) => <Text type="code">{r.tier}</Text>,
    },
    { key: "provider", header: "Provider", width: pixel(115) },
    { key: "url", header: "Endpoint URL", width: proportional(1) },
    { key: "region", header: "Region", width: pixel(95) },
    {
      key: "ewmaTtftMs",
      header: "EWMA TTFT",
      width: pixel(105),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.ewmaTtftMs}
        </Text>
      ),
    },
    {
      key: "gpuKvUsage",
      header: "GPU KV Cache",
      width: pixel(125),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.gpuKvUsage}
        </Text>
      ),
    },
    {
      key: "circuitState",
      header: "Circuit",
      width: pixel(110),
      renderCell: (r) => (
        <HStack gap={1.5} vAlign="center">
          <StatusDot
            variant={
              r.circuitState === "open"
                ? "error"
                : r.circuitState === "half_open"
                  ? "warning"
                  : "success"
            }
            label={r.circuitState}
          />
          <Text type="supporting">{r.circuitState}</Text>
        </HStack>
      ),
    },
  ];

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Live telemetry, provider health, cache analytics &amp; hot reload
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Monitoring &amp; Governance
          </Heading>
          <Text type="supporting" color="secondary">
            Real-time /metrics, /admin/providers/health, 5-component Cost Ledger, and zero-downtime YAML policy validation &amp; reload.
          </Text>
        </VStack>
        <Button
          label={isRefreshing ? "Scraping..." : "Refresh telemetry"}
          variant="secondary"
          size="md"
          icon={<Icon icon={ArrowPathIcon} size="sm" />}
          onClick={onRefresh}
          isLoading={isRefreshing}
        />
      </HStack>

      {!isLive && (
        <Banner
          status="warning"
          title="Live telemetry unavailable"
          description="loom-proxy (:8080) is offline or requires a Metrics/Admin Bearer API key in the sidebar. No synthetic fallback metrics are displayed."
        />
      )}

      {/* Strict Live Telemetry Cards (ZERO silent static fallbacks: LOOM-UI-001) */}
      <Grid columns={{ minWidth: 200, max: 4, repeat: "fit" }} gap={4}>
        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                Total requests
              </Text>
              <Badge label={metrics ? "LIVE" : "OFFLINE"} variant={metrics ? "success" : "neutral"} />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {metrics ? metrics.requestsTotal.toLocaleString() : "—"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {metrics ? `In-flight: ${metrics.inflight} · 499 cancelled: ${metrics.staleCancelled}` : "Connect proxy for live count"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                Cache hit rate
              </Text>
              <Badge label={isLive ? "LIVE" : "OFFLINE"} variant={isLive ? "success" : "neutral"} />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {isLive ? liveHitRate : "—"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {isLive
                ? `L1: ${providersHealth?.l1_cache_hits_total ?? metrics?.l1CacheHits ?? 0} · Prefix: ${providersHealth?.prefix_cache_hits_total ?? metrics?.prefixCacheHits ?? 0} · Coalesced: ${providersHealth?.singleflight_coalesced_total ?? metrics?.singleflightCoalesced ?? 0}`
                : "Connect proxy for cache telemetry"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                Measured actual spend
              </Text>
              <Badge label={isLive ? "LIVE" : "OFFLINE"} variant={isLive ? "success" : "neutral"} />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {isLive
                ? `$${(providersHealth?.actual_spend_usd_total ?? metrics?.actualSpendUsd ?? 0).toFixed(4)}`
                : "—"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {isLive
                ? `Decision: $${(providersHealth?.decision_plane_cost_usd_total ?? metrics?.decisionCostUsd ?? 0).toFixed(4)} · Retry waste: $${(providersHealth?.retry_wasted_usd_total ?? metrics?.retryWasteUsd ?? 0).toFixed(4)}`
                : "5-component Cost Ledger"}
            </Text>
          </VStack>
        </Card>

        <Card padding={4}>
          <VStack gap={1.5}>
            <HStack hAlign="between" vAlign="center">
              <Text type="supporting" color="secondary">
                Net savings &amp; failovers
              </Text>
              <Badge label={isLive ? "LIVE" : "OFFLINE"} variant={isLive ? "success" : "neutral"} />
            </HStack>
            <Heading level={2} accessibilityLevel={3}>
              {isLive
                ? `$${(providersHealth?.net_cost_saved_usd_total ?? metrics?.costSavedUsd ?? 0).toFixed(4)}`
                : "—"}
            </Heading>
            <Text type="supporting" color="secondary" hasTabularNumbers>
              {metrics
                ? `Failovers: ${metrics.failoversTotal} · Redactions: ${metrics.egressRedactions}`
                : "Counterfactual net savings"}
            </Text>
          </VStack>
        </Card>
      </Grid>

      {/* Provider Pool Health & GPU Saturation Table (LOOM-UI-004) */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Provider pool health, EWMA TTFT &amp; GPU saturation
              </Heading>
              <Text type="supporting" color="secondary">
                Live data from GET /admin/providers/health across configured multi-provider endpoints.
              </Text>
            </VStack>
            <Badge
              label={providersHealth ? `${endpointRows.length} endpoints` : "OFFLINE"}
              variant={providersHealth ? "success" : "neutral"}
            />
          </HStack>
          {endpointRows.length > 0 ? (
            <Table<EndpointRow>
              data={endpointRows}
              columns={endpointColumns}
              idKey="id"
              density="compact"
              dividers="rows"
              hasHover
            />
          ) : (
            <Text type="supporting" color="secondary">
              No live provider pool snapshot received yet. Start loom-proxy (:8080) and refresh.
            </Text>
          )}
        </VStack>
      </Card>

      {/* Service Health + Conditional Chaos Control (hidden when mock-upstream unreachable: LOOM-UI-003) */}
      <Grid columns={{ minWidth: 360, max: 2, repeat: "fit" }} gap={4}>
        <Card padding={5}>
          <VStack gap={4}>
            <Heading level={4} accessibilityLevel={2}>
              Service health &amp; cache memory
            </Heading>
            <MetadataList columns={2}>
              <MetadataListItem label="loom-proxy (:8080)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot variant={proxyHealth ? "success" : "neutral"} label="loom-proxy" />
                  <Text type="body">{proxyHealth ? "Healthy" : "Offline"}</Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="loom_brain (:8000)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot
                    variant={
                      brainHealth?.fast_router_ready || brainHealth?.laya_loaded
                        ? "success"
                        : "neutral"
                    }
                    label="loom_brain"
                  />
                  <Text type="body">
                    {brainHealth
                      ? `${brainHealth.routing_mode ?? "fast_first"} (${brainHealth.device})`
                      : "Offline"}
                  </Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="Redis L2 (:6379)">
                <HStack gap={1.5} vAlign="center">
                  <StatusDot
                    variant={proxyHealth?.redis_connected ? "success" : "warning"}
                    label="redis"
                  />
                  <Text type="body">
                    {proxyHealth
                      ? proxyHealth.redis_connected
                        ? "Connected"
                        : "L1 Fail-Open"
                      : "Offline"}
                  </Text>
                </HStack>
              </MetadataListItem>
              <MetadataListItem label="L1 TinyLFU bytes">
                <Text type="body" hasTabularNumbers>
                  {providersHealth
                    ? `${(providersHealth.l1_weighted_bytes / 1024).toFixed(1)} KB`
                    : "—"}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="KV Affinity Hits">
                <Text type="body" hasTabularNumbers>
                  {providersHealth ? providersHealth.kv_affinity_hits_total : "—"}
                </Text>
              </MetadataListItem>
              <MetadataListItem label="Grafana / Prometheus">
                <Text type="code">:3000 / :9090</Text>
              </MetadataListItem>
            </MetadataList>
          </VStack>
        </Card>

        {upstreamHealth ? (
          <Card padding={5}>
            <VStack gap={4}>
              <HStack hAlign="between" vAlign="center">
                <VStack gap={0.5}>
                  <Heading level={4} accessibilityLevel={2}>
                    Deterministic chaos simulator (dev/staging)
                  </Heading>
                  <Text type="supporting" color="secondary">
                    mock-upstream detected on :8081. Switching profiles requires explicit confirmation.
                  </Text>
                </VStack>
                <Badge label={activeProfile} variant="warning" />
              </HStack>

              <SegmentedControl
                label="Select chaos profile"
                value={activeProfile}
                onChange={(v) =>
                  setPendingProfile(v as "normal" | "load_bench" | "chaos_failover")
                }
              >
                <SegmentedControlItem value="normal" label="normal" />
                <SegmentedControlItem value="load_bench" label="load_bench" />
                <SegmentedControlItem value="chaos_failover" label="chaos_failover" />
              </SegmentedControl>

              {profileStatus && <Banner status="info" title={profileStatus} />}
            </VStack>
          </Card>
        ) : (
          <Card padding={5}>
            <VStack gap={3}>
              <Heading level={4} accessibilityLevel={2}>
                Production safety guard
              </Heading>
              <Text type="supporting" color="secondary">
                mock-upstream (:8081) is not attached in this environment; chaos fault-injection controls are automatically hidden.
              </Text>
            </VStack>
          </Card>
        )}
      </Grid>

      {/* Live Online Research Controllers Cockpit (LOOM-V4-002 / LOOM-V4-013) */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center" wrap="wrap" gap={2}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Online research controllers (ACI · LinUCB · Lagrangian · Semantic Cache)
              </Heading>
              <Text type="supporting" color="secondary">
                Closed-loop feedback from loom-proxy → POST /v1/feedback observed live via GET /admin/research/stats.
              </Text>
            </VStack>
            <Badge
              label={researchStats ? "LIVE" : "OFFLINE"}
              variant={researchStats ? "success" : "neutral"}
            />
          </HStack>
          <MetadataList columns={4}>
            <MetadataListItem label="ACI Conformal Risk">
              <Text type="body" hasTabularNumbers>
                {researchStats
                  ? `${researchStats.aci.enabled ? "ON" : "OFF"} · α=${researchStats.aci.alpha_t.toFixed(3)} · q̂=${researchStats.aci.current_q_hat.toFixed(2)}`
                  : "—"}
              </Text>
            </MetadataListItem>
            <MetadataListItem label="LinUCB Bandit">
              <Text type="body" hasTabularNumbers>
                {researchStats
                  ? `${researchStats.bandit.enabled ? "ON" : "OFF"} · ${researchStats.bandit.updates_total} updates`
                  : "—"}
              </Text>
            </MetadataListItem>
            <MetadataListItem label="Guardrailed Semantic Cache">
              <Text type="body" hasTabularNumbers>
                {researchStats
                  ? `${researchStats.semantic_cache.enabled ? "ON" : "OFF"} · ${researchStats.semantic_cache.hits} hits / ${researchStats.semantic_cache.guardrail_bypasses} guarded`
                  : "—"}
              </Text>
            </MetadataListItem>
            <MetadataListItem label="Lagrangian SLA Duals">
              <Text type="body" hasTabularNumbers>
                {researchStats?.lagrangian
                  ? `${researchStats.lagrangian.enabled ? "ON" : "OFF"} · λc=${researchStats.lagrangian.lambda_cost.toFixed(2)} · λl=${researchStats.lagrangian.lambda_latency.toFixed(2)}`
                  : "Standby"}
              </Text>
            </MetadataListItem>
          </MetadataList>
        </VStack>
      </Card>

      {/* Live Routing Policy YAML Validator & Atomic Hot Reload (LOOM-UI-004) */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center" wrap="wrap" gap={2}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Routing policy YAML validator &amp; atomic hot reload
              </Heading>
              <Text type="supporting" color="secondary">
                Validate schema invariants via POST /admin/policy/validate and atomically swap live routing via ArcSwap (POST /admin/reload).
              </Text>
            </VStack>
            <HStack gap={2}>
              <Button
                label="Validate YAML"
                variant="secondary"
                size="sm"
                icon={<Icon icon={CheckCircleIcon} size="sm" />}
                onClick={handleValidateYaml}
              />
              <Button
                label="Apply hot reload"
                variant="primary"
                size="sm"
                onClick={() => setIsReloadConfirmOpen(true)}
              />
            </HStack>
          </HStack>

          <TextArea
            label="routing_policy.yaml"
            value={policyYaml}
            onChange={(v) => setPolicyYaml(v)}
            rows={8}
            width="100%"
          />

          {validationResult && (
            <Banner
              status={validationResult.valid ? "success" : "error"}
              title={
                validationResult.valid
                  ? `Valid policy v${validationResult.version} (${validationResult.tier_count} tiers, ${validationResult.provider_count} providers)`
                  : "Policy validation failed"
              }
              description={
                validationResult.valid
                  ? "Ready for zero-downtime ArcSwap reload."
                  : validationResult.errors.join("; ")
              }
            />
          )}

          {reloadNotice && <Banner status="info" title={reloadNotice} />}
        </VStack>
      </Card>

      {/* Virtual API Keys & Durable SQLite WAL Policy History (LOOM-V4-010) */}
      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center" wrap="wrap" gap={2}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Virtual API keys &amp; policy revision history
              </Heading>
              <Text type="supporting" color="secondary">
                Redacted metadata from GET /admin/keys &amp; GET /admin/policy/history (secrets are SHA-256 hashed and never returned).
              </Text>
            </VStack>
            <HStack gap={2}>
              <Badge
                label={adminKeys?.store_enabled ? "SQLite WAL Durable" : "In-Memory"}
                variant={adminKeys?.store_enabled ? "success" : "neutral"}
              />
              <Badge
                label={adminKeys ? `${keyRows.length} keys` : "OFFLINE"}
                variant={adminKeys ? "success" : "neutral"}
              />
            </HStack>
          </HStack>

          <Grid columns={{ minWidth: 180, max: 3, repeat: "fit" }} gap={3}>
            <TextInput
              label="New Key ID"
              value={newKeyId}
              onChange={setNewKeyId}
              placeholder="acme-prod-v2"
              width="100%"
            />
            <TextInput
              label="Tenant ID"
              value={newTenantId}
              onChange={setNewTenantId}
              placeholder="acme"
              width="100%"
            />
            <TextInput
              label="Secret or sha256:<hex>"
              value={newKeySecret}
              onChange={setNewKeySecret}
              type="password"
              placeholder="sk-loom-..."
              width="100%"
            />
            <TextInput
              label="Max Budget USD (optional)"
              value={newKeyBudget}
              onChange={setNewKeyBudget}
              placeholder="25.00"
              width="100%"
            />
            <TextInput
              label="Rate Limit RPM (optional)"
              value={newKeyRpm}
              onChange={setNewKeyRpm}
              placeholder="120"
              width="100%"
            />
            <VStack gap={1}>
              <Text type="supporting" color="secondary">
                Role
              </Text>
              <SegmentedControl
                label="Virtual key role"
                value={newKeyRole}
                onChange={(v) => setNewKeyRole(v as "inference" | "metrics" | "admin")}
                size="sm"
              >
                <SegmentedControlItem value="inference" label="inference" />
                <SegmentedControlItem value="metrics" label="metrics" />
                <SegmentedControlItem value="admin" label="admin" />
              </SegmentedControl>
            </VStack>
          </Grid>

          <HStack hAlign="end">
            <Button
              label="Provision / rotate key"
              variant="primary"
              size="sm"
              icon={<Icon icon={KeyIcon} size="sm" />}
              onClick={() => void handleProvisionKey()}
            />
          </HStack>

          {keyNotice && <Banner status="info" title={keyNotice} />}

          {keyRows.length > 0 ? (
            <Table<KeyRow>
              data={keyRows}
              columns={keyColumns}
              idKey="id"
              density="compact"
              dividers="rows"
              hasHover
            />
          ) : (
            <Text type="supporting" color="secondary">
              {adminKeys
                ? `No virtual keys provisioned yet (auth_mode: ${adminKeys.auth_mode}).`
                : "Connect loom-proxy with an Admin key (or disabled_local mode) to inspect virtual keys."}
            </Text>
          )}

          {revisionRows.length > 0 && (
            <VStack gap={2}>
              <Heading level={5} accessibilityLevel={3}>
                Recent SQLite WAL policy revisions
              </Heading>
              <Table<RevisionRow>
                data={revisionRows}
                columns={revisionColumns}
                idKey="id"
                density="compact"
                dividers="rows"
              />
            </VStack>
          )}
        </VStack>
      </Card>

      {/* Confirmation Dialog for Chaos Profile Switch (LOOM-UI-003) */}
      <AlertDialog
        isOpen={pendingProfile !== null}
        onOpenChange={(open) => {
          if (!open) setPendingProfile(null);
        }}
        title={`Switch chaos profile to "${pendingProfile ?? ""}"?`}
        description="Changing the mock-upstream fault profile immediately alters error rates and artificial latencies for all traffic routed to mock-upstream."
        actionLabel="Switch profile"
        actionVariant="destructive"
        onAction={confirmProfileSwitch}
      />

      {/* Confirmation Dialog for Live Policy Hot Reload (LOOM-UI-004) */}
      <AlertDialog
        isOpen={isReloadConfirmOpen}
        onOpenChange={setIsReloadConfirmOpen}
        title="Atomically hot-reload live routing policy?"
        description="This validates and swaps the active routing_policy.yaml across loom-proxy immediately without restarting active connections."
        actionLabel="Apply reload"
        actionVariant="primary"
        onAction={handleConfirmReload}
      />

      {/* Confirmation Dialog for Immediate Virtual Key Revocation (LOOM-V4-010) */}
      <AlertDialog
        isOpen={pendingRevokeKeyId !== null}
        onOpenChange={(open) => {
          if (!open) setPendingRevokeKeyId(null);
        }}
        title={`Revoke virtual API key "${pendingRevokeKeyId ?? ""}"?`}
        description="Revocation takes effect immediately across all requests and is persisted to SQLite WAL / Redis distributed sync when enabled."
        actionLabel="Revoke key"
        actionVariant="destructive"
        onAction={() => void handleConfirmRevokeKey()}
      />
    </VStack>
  );
}
