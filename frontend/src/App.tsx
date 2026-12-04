import { useCallback, useEffect, useState } from "react";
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
import { HStack } from "@astryxdesign/core/Stack";
import { Text } from "@astryxdesign/core/Text";
import { StatusDot } from "@astryxdesign/core/StatusDot";
import { Link } from "@astryxdesign/core/Link";
import {
  Squares2X2Icon,
  CommandLineIcon,
  ChartBarSquareIcon,
  SignalIcon,
  ServerStackIcon,
  DocumentTextIcon,
} from "@heroicons/react/24/outline";

import {
  fetchBrainHealth,
  fetchPrometheusMetrics,
  fetchProxyHealth,
  fetchUpstreamHealth,
  type BrainHealth,
  type ParsedPrometheusMetrics,
  type ProxyHealth,
  type UpstreamHealth,
} from "./api/loomApi";
import { OverviewView } from "./views/OverviewView";
import { PlaygroundView } from "./views/PlaygroundView";
import { BenchmarksView } from "./views/BenchmarksView";
import { MonitoringView } from "./views/MonitoringView";

type TabId = "overview" | "playground" | "benchmarks" | "monitoring";

const TAB_LABELS: Record<TabId, string> = {
  overview: "Overview",
  playground: "Routing Playground",
  benchmarks: "Benchmarks & Eval",
  monitoring: "Monitoring & Chaos",
};

function readInitialTab(): TabId {
  const params = new URLSearchParams(window.location.search);
  const t = params.get("tab");
  if (t === "playground" || t === "benchmarks" || t === "monitoring" || t === "overview") {
    return t;
  }
  return "overview";
}

export default function App() {
  const [activeTab, setActiveTab] = useState<TabId>(readInitialTab);
  const [proxyHealth, setProxyHealth] = useState<ProxyHealth | null>(null);
  const [brainHealth, setBrainHealth] = useState<BrainHealth | null>(null);
  const [upstreamHealth, setUpstreamHealth] = useState<UpstreamHealth | null>(null);
  const [metrics, setMetrics] = useState<ParsedPrometheusMetrics | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);

  const refreshAll = useCallback(async () => {
    setIsRefreshing(true);
    const [p, b, u, m] = await Promise.all([
      fetchProxyHealth(),
      fetchBrainHealth(),
      fetchUpstreamHealth(),
      fetchPrometheusMetrics(),
    ]);
    setProxyHealth(p);
    setBrainHealth(b);
    setUpstreamHealth(u);
    setMetrics(m);
    setIsRefreshing(false);
  }, []);

  useEffect(() => {
    void refreshAll();
  }, [refreshAll]);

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
                Loom Router
              </Text>
              <Text type="supporting" color="secondary">
                /
              </Text>
              <Text type="body" weight="semibold">
                {TAB_LABELS[activeTab]}
              </Text>
            </HStack>
          }
          endContent={
            <HStack gap={4} vAlign="center">
              <HStack gap={1.5} vAlign="center">
                <StatusDot
                  variant={proxyHealth ? "success" : "neutral"}
                  label="Router state"
                />
                <Text type="supporting" color="secondary">
                  {proxyHealth ? "Proxy connected (:8080)" : "Offline snapshot mode"}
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
          resizable={{ defaultWidth: 256, minWidth: 220, maxWidth: 320 }}
          header={
            <SideNavHeading
              heading="Loom"
              subheading="Inference Router"
              icon={<NavIcon icon={<Icon icon={ServerStackIcon} size="sm" />} />}
              headingHref="?tab=overview"
            />
          }
          footer={
            <SideNavSection title="References" isHeaderHidden>
              <SideNavItem
                label="Visual guide (PDF)"
                icon={DocumentTextIcon}
                href="https://github.com/yuno7777/loom/blob/main/docs/LOOM_GUIDE.pdf"
              />
            </SideNavSection>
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
              label="Monitoring & Chaos"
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
                  variant={brainHealth?.laya_loaded ? "success" : "neutral"}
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
            {activeTab === "overview" && (
              <OverviewView
                proxyHealth={proxyHealth}
                brainHealth={brainHealth}
                upstreamHealth={upstreamHealth}
                isRefreshing={isRefreshing}
                onRefresh={() => void refreshAll()}
                onNavigate={navigate}
              />
            )}
            {activeTab === "playground" && <PlaygroundView />}
            {activeTab === "benchmarks" && <BenchmarksView />}
            {activeTab === "monitoring" && (
              <MonitoringView
                proxyHealth={proxyHealth}
                brainHealth={brainHealth}
                upstreamHealth={upstreamHealth}
                metrics={metrics}
                isRefreshing={isRefreshing}
                onRefresh={() => void refreshAll()}
              />
            )}
          </LayoutContent>
        }
      />
    </AppShell>
  );
}
