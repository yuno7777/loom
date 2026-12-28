import { Suspense, lazy, useCallback, useEffect, useState } from "react";
import { AppShell } from "@astryxdesign/core/AppShell";
import { TopNav } from "@astryxdesign/core/TopNav";
import {
  SideNav,
  SideNavHeading,
  SideNavItem,
  SideNavSection,
} from "@astryxdesign/core/SideNav";
import { NavIcon } from "@astryxdesign/core/NavIcon";
import { Icon } from "@astryxdesign/core/Icon";
import { Divider } from "@astryxdesign/core/Divider";
import { Layout, LayoutContent } from "@astryxdesign/core/Layout";
import { HStack, VStack } from "@astryxdesign/core/Stack";
import { Text } from "@astryxdesign/core/Text";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { Badge } from "@astryxdesign/core/Badge";
import { Link } from "@astryxdesign/core/Link";
import { TextInput } from "@astryxdesign/core/TextInput";
import { SegmentedControl, SegmentedControlItem } from "@astryxdesign/core/SegmentedControl";
import { Card } from "@astryxdesign/core/Card";
import {
  Squares2X2Icon,
  CommandLineIcon,
  ChartBarSquareIcon,
  SignalIcon,
  ServerStackIcon,
  DocumentTextIcon,
} from "@heroicons/react/24/outline";

import {
  fetchAdminKeys,
  fetchAdminPolicy,
  fetchAdminTraces,
  fetchBrainHealth,
  fetchPolicyHistory,
  fetchPrometheusMetrics,
  fetchProvidersHealth,
  fetchProxyHealth,
  fetchResearchStats,
  fetchUpstreamHealth,
  type AdminKeysSnapshot,
  type AdminPolicySnapshot,
  type BillingTraceEvent,
  type BrainHealth,
  type ParsedPrometheusMetrics,
  type PolicyHistorySnapshot,
  type ProvidersHealthSnapshot,
  type ProxyHealth,
  type ResearchStatsSnapshot,
  type UpstreamHealth,
} from "./api/loomApi";

const OverviewView = lazy(() =>
  import("./views/OverviewView").then((m) => ({ default: m.OverviewView })),
);
const PlaygroundView = lazy(() =>
  import("./views/PlaygroundView").then((m) => ({ default: m.PlaygroundView })),
);
const BenchmarksView = lazy(() =>
  import("./views/BenchmarksView").then((m) => ({ default: m.BenchmarksView })),
);
const MonitoringView = lazy(() =>
  import("./views/MonitoringView").then((m) => ({ default: m.MonitoringView })),
);

type TabId = "overview" | "playground" | "benchmarks" | "monitoring";
type PollInterval = "off" | "5s" | "15s";

const TAB_LABELS: Record<TabId, string> = {
  overview: "Overview",
  playground: "Routing Playground",
  benchmarks: "Benchmarks & Eval",
  monitoring: "Monitoring & Governance",
};

function readInitialTab(): TabId {
  const params = new URLSearchParams(window.location.search);
  const t = params.get("tab");
  if (t === "playground" || t === "benchmarks" || t === "monitoring" || t === "overview") {
    return t;
  }
  return "overview";
}

function readStoredApiKey(): string {
  try {
    return window.sessionStorage.getItem("loom_console_api_key") ?? "";
  } catch {
    return "";
  }
}

export default function App() {
  const [activeTab, setActiveTab] = useState<TabId>(readInitialTab);
  const [apiKey, setApiKey] = useState<string>(readStoredApiKey);
  const [pollInterval, setPollInterval] = useState<PollInterval>("15s");
  const [proxyHealth, setProxyHealth] = useState<ProxyHealth | null>(null);
  const [brainHealth, setBrainHealth] = useState<BrainHealth | null>(null);
  const [upstreamHealth, setUpstreamHealth] = useState<UpstreamHealth | null>(null);
  const [metrics, setMetrics] = useState<ParsedPrometheusMetrics | null>(null);
  const [policySnapshot, setPolicySnapshot] = useState<AdminPolicySnapshot | null>(null);
  const [providersHealth, setProvidersHealth] = useState<ProvidersHealthSnapshot | null>(null);
  const [adminTraces, setAdminTraces] = useState<BillingTraceEvent[] | null>(null);
  const [researchStats, setResearchStats] = useState<ResearchStatsSnapshot | null>(null);
  const [adminKeys, setAdminKeys] = useState<AdminKeysSnapshot | null>(null);
  const [policyHistory, setPolicyHistory] = useState<PolicyHistorySnapshot | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);

  const handleApiKeyChange = (val: string) => {
    setApiKey(val);
    try {
      if (val.trim()) {
        window.sessionStorage.setItem("loom_console_api_key", val.trim());
      } else {
        window.sessionStorage.removeItem("loom_console_api_key");
      }
    } catch {
      // sessionStorage may be unavailable in strict privacy contexts
    }
  };

  const refreshAll = useCallback(async () => {
    setIsRefreshing(true);
    const [p, b, u, m, pol, prov, tr, rs, keys, hist] = await Promise.all([
      fetchProxyHealth(),
      fetchBrainHealth(),
      fetchUpstreamHealth(),
      fetchPrometheusMetrics(apiKey),
      fetchAdminPolicy(apiKey),
      fetchProvidersHealth(apiKey),
      fetchAdminTraces(apiKey),
      fetchResearchStats(apiKey),
      fetchAdminKeys(apiKey),
      fetchPolicyHistory(apiKey),
    ]);
    setProxyHealth(p);
    setBrainHealth(b);
    setUpstreamHealth(u);
    setMetrics(m);
    setPolicySnapshot(pol);
    setProvidersHealth(prov);
    setAdminTraces(tr);
    setResearchStats(rs);
    setAdminKeys(keys);
    setPolicyHistory(hist);
    setIsRefreshing(false);
  }, [apiKey]);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

  useEffect(() => {
    if (pollInterval === "off") return;
    const ms = pollInterval === "5s" ? 5000 : 15000;
    const id = window.setInterval(() => {
      void refreshAll();
    }, ms);
    return () => window.clearInterval(id);
  }, [pollInterval, refreshAll]);

  const navigate = (tab: TabId) => {
    setActiveTab(tab);
    const url = new URL(window.location.href);
    url.searchParams.set("tab", tab);
    window.history.replaceState({}, "", url.toString());
  };

  return (
    <AppShell
      contentPadding={0}
      variant="elevated"
      topNav={
        <TopNav
          label="Console navigation"
          startContent={
            <HStack gap={2} vAlign="center">
              <Text type="supporting" color="secondary">
                Loom Gateway
              </Text>
              <Text type="supporting" color="secondary">
                /
              </Text>
              <Text type="body" weight="semibold">
                {TAB_LABELS[activeTab]}
              </Text>
              <Badge
                label={proxyHealth ? "LIVE" : "OFFLINE"}
                variant={proxyHealth ? "success" : "warning"}
              />
            </HStack>
          }
          endContent={
            <HStack gap={3} vAlign="center" wrap="wrap">
              <SegmentedControl
                label="Auto refresh interval"
                value={pollInterval}
                onChange={(v) => setPollInterval(v as PollInterval)}
                size="sm"
              >
                <SegmentedControlItem value="5s" label="5s" />
                <SegmentedControlItem value="15s" label="15s" />
                <SegmentedControlItem value="off" label="Paused" />
              </SegmentedControl>
              <HStack gap={1.5} vAlign="center">
                <StatusDot
                  variant={proxyHealth ? "success" : "neutral"}
                  label="Router state"
                />
                <Text type="supporting" color="secondary">
                  {proxyHealth ? "Proxy connected (:8080)" : "Proxy unreachable"}
                </Text>
              </HStack>
              <Link href="https://github.com/yuno7777/loom/blob/main/docs/API_SPECIFICATION.md">
                API spec
              </Link>
            </HStack>
          }
        />
      }
      sideNav={
        <SideNav
          collapsible
          resizable={{ defaultWidth: 264, minWidth: 224, maxWidth: 320 }}
          header={
            <SideNavHeading
              heading="Loom"
              subheading="Inference Gateway v0.4"
              icon={<NavIcon icon={<Icon icon={ServerStackIcon} size="sm" />} />}
              headingHref="?tab=overview"
            />
          }
          footer={
            <VStack gap={3}>
              <TextInput
                label="Bearer API Key (optional)"
                description="Session-scoped token for /admin/* & /v1/*"
                value={apiKey}
                onChange={handleApiKeyChange}
                type="password"
                width="100%"
              />
              <SideNavSection title="References" isHeaderHidden>
                <SideNavItem
                  label="Architecture docs"
                  icon={DocumentTextIcon}
                  href="https://github.com/yuno7777/loom/blob/main/docs/ARCHITECTURE.md"
                />
              </SideNavSection>
            </VStack>
          }
        >
          <SideNavSection title="Console">
            <SideNavItem
              label="Overview"
              icon={Squares2X2Icon}
              isSelected={activeTab === "overview"}
              onClick={() => navigate("overview")}
            />
            <SideNavItem
              label="Routing Playground"
              icon={CommandLineIcon}
              isSelected={activeTab === "playground"}
              onClick={() => navigate("playground")}
            />
            <SideNavItem
              label="Benchmarks & Eval"
              icon={ChartBarSquareIcon}
              isSelected={activeTab === "benchmarks"}
              onClick={() => navigate("benchmarks")}
            />
            <SideNavItem
              label="Monitoring & Governance"
              icon={SignalIcon}
              isSelected={activeTab === "monitoring"}
              onClick={() => navigate("monitoring")}
            />
          </SideNavSection>
          <Divider />
          <SideNavSection title="Active planes">
            <SideNavItem
              label="loom-proxy :8080"
              endContent={
                <StatusDot
                  variant={proxyHealth ? "success" : "neutral"}
                  label="loom-proxy"
                />
              }
              onClick={() => navigate("monitoring")}
            />
            <SideNavItem
              label="loom_brain :8000"
              endContent={
                <StatusDot
                  variant={
                    brainHealth?.fast_router_ready || brainHealth?.laya_loaded
                      ? "success"
                      : "neutral"
                  }
                  label="loom_brain"
                />
              }
              onClick={() => navigate("monitoring")}
            />
            <SideNavItem
              label="mock-upstream :8081"
              endContent={
                <StatusDot
                  variant={upstreamHealth ? "success" : "neutral"}
                  label="mock-upstream"
                />
              }
              onClick={() => navigate("monitoring")}
            />
          </SideNavSection>
        </SideNav>
      }
    >
      <Layout
        height="fill"
        content={
          <LayoutContent padding={6}>
            <Suspense
              fallback={
                <Card padding={5}>
                  <Text type="supporting" color="secondary">
                    Loading console module...
                  </Text>
                </Card>
              }
            >
              {activeTab === "overview" && (
                <OverviewView
                  proxyHealth={proxyHealth}
                  brainHealth={brainHealth}
                  upstreamHealth={upstreamHealth}
                  policySnapshot={policySnapshot}
                  providersHealth={providersHealth}
                  isRefreshing={isRefreshing}
                  onRefresh={() => void refreshAll()}
                  onNavigate={navigate}
                />
              )}
              {activeTab === "playground" && (
                <PlaygroundView
                  apiKey={apiKey}
                  liveTraces={adminTraces}
                  onRefreshTraces={() => void refreshAll()}
                />
              )}
              {activeTab === "benchmarks" && <BenchmarksView />}
              {activeTab === "monitoring" && (
                <MonitoringView
                  apiKey={apiKey}
                  proxyHealth={proxyHealth}
                  brainHealth={brainHealth}
                  upstreamHealth={upstreamHealth}
                  metrics={metrics}
                  providersHealth={providersHealth}
                  researchStats={researchStats}
                  adminKeys={adminKeys}
                  policyHistory={policyHistory}
                  isRefreshing={isRefreshing}
                  onRefresh={() => void refreshAll()}
                />
              )}
            </Suspense>
          </LayoutContent>
        }
      />
    </AppShell>
  );
}
