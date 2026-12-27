import { VStack, HStack } from "@astryxdesign/core/Stack";
import { Grid } from "@astryxdesign/core/Grid";
import { Card } from "@astryxdesign/core/Card";
import { Heading, Text } from "@astryxdesign/core/Text";
import { Badge } from "@astryxdesign/core/Badge";
import { Banner } from "@astryxdesign/core/Banner";
import { ProgressBar } from "@astryxdesign/core/ProgressBar";
import { MetadataList, MetadataListItem } from "@astryxdesign/core/MetadataList";
import { Table, pixel, proportional } from "@astryxdesign/core/Table";
import type { TableColumn } from "@astryxdesign/core/Table";
import {
  BarChart,
  Bar,
  XAxis,
  YAxis,
  CartesianGrid,
  Tooltip,
  ResponsiveContainer,
} from "recharts";

import {
  COST_COMPARISON_DATA,
  EVAL_STRATEGIES,
  HARDWARE_PROFILE,
  LOAD_SUITES,
  type EvalStrategyRow,
  type LoadSuiteRow,
} from "../data/benchmarks";

function CostTooltip({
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
          {label}
        </Text>
        <Text type="body" weight="semibold" hasTabularNumbers>
          ${payload[0].value.toLocaleString("en-US", { minimumFractionDigits: 2 })} / 1M reqs
        </Text>
      </VStack>
    </Card>
  );
}

export function BenchmarksView() {
  const suiteColumns: TableColumn<LoadSuiteRow>[] = [
    {
      key: "suite",
      header: "Suite",
      width: pixel(90),
      renderCell: (r) => (
        <Text type="body" weight="semibold">
          {r.suite}
        </Text>
      ),
    },
    { key: "workload", header: "Workload", width: proportional(1) },
    {
      key: "requests",
      header: "Requests",
      width: pixel(110),
      renderCell: (r) => (
        <Text type="body" hasTabularNumbers>
          {r.requests}
        </Text>
      ),
    },
    {
      key: "successRate",
      header: "Success",
      width: pixel(100),
      renderCell: (r) => <Badge label={r.successRate} variant="success" />,
    },
    {
      key: "throughput",
      header: "Throughput",
      width: pixel(130),
      renderCell: (r) => (
        <Text type="body" weight="medium" hasTabularNumbers>
          {r.throughput}
        </Text>
      ),
    },
    {
      key: "p50Ms",
      header: "p50 / p99",
      width: pixel(170),
      renderCell: (r) => (
        <Text type="supporting" color="secondary" hasTabularNumbers>
          {r.p50Ms} / {r.p99Ms}
        </Text>
      ),
    },
    {
      key: "finding",
      header: "Measured artifact finding",
      width: proportional(1.2),
      renderCell: (r) => (
        <Text type="supporting" color="secondary">
          {r.finding}
        </Text>
      ),
    },
  ];

  const evalColumns: TableColumn<EvalStrategyRow>[] = [
    {
      key: "strategy",
      header: "Strategy",
      width: pixel(240),
      renderCell: (r) => (
        <Text type="code" weight="medium">
          {r.strategy}
        </Text>
      ),
    },
    {
      key: "status",
      header: "Status",
      width: pixel(135),
      renderCell: (r) => (
        <Badge
          label={r.status}
          variant={r.status === "Evaluated" ? "success" : "neutral"}
        />
      ),
    },
    {
      key: "accuracyPct",
      header: "Routing accuracy",
      width: proportional(1),
      renderCell: (r) =>
        r.accuracyPct !== null ? (
          <VStack gap={1}>
            <ProgressBar
              value={r.accuracyPct}
              max={100}
              label={`${r.strategy} accuracy`}
              isLabelHidden
            />
            <Text type="supporting" hasTabularNumbers>
              {r.accuracyPct.toFixed(2)}% (Macro-F1 {r.macroF1})
            </Text>
          </VStack>
        ) : (
          <Text type="supporting" color="secondary">
            —
          </Text>
        ),
    },
    {
      key: "underRoutePct",
      header: "Under-route",
      width: pixel(105),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.underRoutePct}
        </Text>
      ),
    },
    {
      key: "injectionRecallPct",
      header: "Inj. recall",
      width: pixel(100),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.injectionRecallPct}
        </Text>
      ),
    },
    {
      key: "p50Ms",
      header: "CPU Latency",
      width: pixel(135),
      renderCell: (r) => (
        <Text type="supporting" hasTabularNumbers>
          {r.p50Ms}
        </Text>
      ),
    },
    {
      key: "costReductionPct",
      header: "Cost saved",
      width: pixel(110),
      renderCell: (r) =>
        r.costReductionPct !== null ? (
          <Text type="body" weight="semibold" hasTabularNumbers>
            {r.costReductionPct.toFixed(2)}%
          </Text>
        ) : (
          <Text type="supporting" color="secondary">
            —
          </Text>
        ),
    },
  ];

  return (
    <VStack gap={5}>
      <HStack hAlign="between" vAlign="center" wrap="wrap" gap={3}>
        <VStack gap={1}>
          <Text type="supporting" color="secondary">
            Recorded benchmark artifacts · bench/results/
          </Text>
          <Heading level={2} accessibilityLevel={1}>
            Benchmarks &amp; Evaluation
          </Heading>
          <Text type="supporting" color="secondary">
            Verified OOD 150-prompt INT8 routing Pareto results and historical data-plane load-test snapshots.
          </Text>
        </VStack>
        <Badge label="STATIC SNAPSHOT ARTIFACTS" variant="neutral" />
      </HStack>

      <Banner
        status="info"
        title="Static benchmark artifacts — not live traffic"
        description="Cached mock proxy throughput (Suite A) must never be conflated with uncached real-model inference throughput. Re-run locally via bench/run_load_test.py and python -m loom_eval.benchmarks."
      />

      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <Heading level={4} accessibilityLevel={2}>
              Data-plane &amp; chaos load suites
            </Heading>
            <Badge label="STATIC SNAPSHOT" variant="neutral" />
          </HStack>
          <Table<LoadSuiteRow>
            data={LOAD_SUITES}
            columns={suiteColumns}
            idKey="id"
            density="compact"
            dividers="rows"
            hasHover
          />
        </VStack>
      </Card>

      <Card padding={5}>
        <VStack gap={4}>
          <HStack hAlign="between" vAlign="center">
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Control-plane routing &amp; safety evaluation (loom_eval)
              </Heading>
              <Text type="supporting" color="secondary">
                Includes Milestone 5 un-leaked 150-prompt OOD benchmark + 40-prompt multilingual/obfuscated safety set (0.0% benign FPR).
              </Text>
            </VStack>
            <Badge label="STATIC SNAPSHOT" variant="neutral" />
          </HStack>
          <Table<EvalStrategyRow>
            data={EVAL_STRATEGIES}
            columns={evalColumns}
            idKey="id"
            density="compact"
            dividers="rows"
            hasHover
          />
        </VStack>
      </Card>

      <Grid columns={{ minWidth: 360, max: 2, repeat: "fit" }} gap={4}>
        <Card padding={5}>
          <VStack gap={4}>
            <VStack gap={0.5}>
              <Heading level={4} accessibilityLevel={2}>
                Blended cost per 1M requests (USD)
              </Heading>
              <Text type="supporting" color="secondary">
                Evaluated at 500 input / 250 output tokens vs. $6,250.00 frontier baseline.
              </Text>
            </VStack>
            <ResponsiveContainer width="100%" height={200}>
              <BarChart
                data={COST_COMPARISON_DATA}
                layout="vertical"
                margin={{ top: 4, right: 20, left: 10, bottom: 4 }}
              >
                <CartesianGrid horizontal={false} stroke="var(--color-border)" />
                <XAxis
                  type="number"
                  domain={[0, 6500]}
                  tick={{
                    fontSize: "var(--font-size-sm)",
                    fill: "var(--color-text-secondary)",
                  }}
                  axisLine={false}
                  tickLine={false}
                />
                <YAxis
                  type="category"
                  dataKey="strategy"
                  width={140}
                  tick={{
                    fontSize: "var(--font-size-sm)",
                    fill: "var(--color-text-secondary)",
                  }}
                  axisLine={false}
                  tickLine={false}
                />
                <Tooltip content={<CostTooltip />} />
                <Bar
                  dataKey="costUsd"
                  fill="var(--color-data-categorical-blue)"
                  radius={[0, 4, 4, 0]}
                  barSize={22}
                  isAnimationActive={false}
                />
              </BarChart>
            </ResponsiveContainer>
          </VStack>
        </Card>

        <Card padding={5}>
          <VStack gap={4}>
            <Heading level={4} accessibilityLevel={2}>
              Hardware &amp; toolchain provenance
            </Heading>
            <MetadataList columns={2}>
              <MetadataListItem label="CPU">{HARDWARE_PROFILE.cpuModel}</MetadataListItem>
              <MetadataListItem label="Logical cores">
                {HARDWARE_PROFILE.logicalCores} threads
              </MetadataListItem>
              <MetadataListItem label="Total RAM">{HARDWARE_PROFILE.ramGb} GB</MetadataListItem>
              <MetadataListItem label="OS">
                {HARDWARE_PROFILE.os} ({HARDWARE_PROFILE.arch})
              </MetadataListItem>
              <MetadataListItem label="Rust / Loadgen">
                {HARDWARE_PROFILE.rustc} · {HARDWARE_PROFILE.oha}
              </MetadataListItem>
              <MetadataListItem label="Python / Docker">
                {HARDWARE_PROFILE.uv} · {HARDWARE_PROFILE.docker}
              </MetadataListItem>
            </MetadataList>
          </VStack>
        </Card>
      </Grid>
    </VStack>
  );
}
