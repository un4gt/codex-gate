import type { AppDataContext } from "@/App";
import { usePageHeaderSlot } from "@/App";
import { loadStatsLive, loadStatsOverview } from "@/lib/api";
import { formatCompactInteger, formatMs } from "@/lib/format";
import { getIntlLocale, t, useI18n } from "@/lib/i18n";
import { cacheHitRate } from "@/lib/logMetrics";
import {
  aggregateUsageBreakdown,
  calculateOverviewPricing,
  totalUsageTokens,
} from "@/lib/pricing";
import type {
  ConnectionSettings,
  StatsDimensionMetricsRow,
  StatsLiveResponse,
  StatsOverviewResponse,
  StatsPeriod,
  StatsSeriesPoint,
} from "@/lib/types";
import { useRemoteResource } from "@/lib/useRemoteResource";
import CheckCircleOutlineOutlined from "@mui/icons-material/CheckCircleOutlineOutlined";
import ErrorOutlineOutlined from "@mui/icons-material/ErrorOutlineOutlined";
import OpenInNewOutlined from "@mui/icons-material/OpenInNewOutlined";
import RadioButtonCheckedOutlined from "@mui/icons-material/RadioButtonCheckedOutlined";
import ReceiptLongOutlined from "@mui/icons-material/ReceiptLongOutlined";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Grid from "@mui/material/Grid";
import Paper from "@mui/material/Paper";
import Skeleton from "@mui/material/Skeleton";
import Stack from "@mui/material/Stack";
import {
  type CssVarsTheme,
  useColorScheme,
  useTheme,
} from "@mui/material/styles";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import useMediaQuery from "@mui/material/useMediaQuery";
import { BarChart } from "@mui/x-charts/BarChart";
import { LineChart, lineClasses } from "@mui/x-charts/LineChart";
import Decimal from "decimal.js-light";
import { type ReactNode, useCallback, useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { Link, useInRouterContext } from "react-router";
import { ReceiptDialog } from "./console/ReceiptDialog";

const OVERVIEW_PERIODS: ReadonlyArray<{ value: StatsPeriod; label: string }> = [
  { value: "today", label: "今天" },
  { value: "24h", label: "近 24 小时" },
  { value: "week", label: "近 7 天" },
  { value: "month", label: "近 30 天" },
  { value: "this_month", label: "本月" },
  { value: "custom", label: "自定义" },
];

const readingFontSx = {
  fontFamily:
    'ui-monospace, "Cascadia Code", SFMono-Regular, Consolas, monospace',
  fontVariantNumeric: "tabular-nums",
} as const;

function shanghaiDateOffset(daysOffset: number): string {
  const now = new Date(Date.now() + daysOffset * 86_400_000);
  const parts = new Intl.DateTimeFormat("en-CA", {
    timeZone: "Asia/Shanghai",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(now);
  const get = (type: string) => parts.find((p) => p.type === type)?.value ?? "";
  return `${get("year")}-${get("month")}-${get("day")}`;
}

export function costSeriesValue(point: StatsSeriesPoint): number | null {
  if (point.cost_usd === undefined) return null;
  const totalReqs = point.request_success + point.request_failed;
  const priced = point.priced_requests ?? 0;
  if (totalReqs > 0 && priced === 0) return null;
  const num = Number(point.cost_usd);
  return Number.isFinite(num) ? num : null;
}

export function formatUsdClean(
  amount: Decimal,
  pricedRequests: number,
  unpricedRequests = 0,
): string {
  if (pricedRequests <= 0 && unpricedRequests > 0) return t("未定价");
  const base =
    amount.isPositive() && amount.lessThan("0.01")
      ? "< $0.01"
      : `$${amount.toFixed(2)}`;
  return unpricedRequests > 0 ? `${base}*` : base;
}

export function usageSeriesValue(
  point: StatsSeriesPoint,
  value: number,
): number | null {
  return point.request_success + point.request_failed > 0 &&
    point.usage_observed_requests === 0
    ? null
    : value;
}

function formatAvgUsd(totalUsd: Decimal, pricedRequests: number): string {
  if (pricedRequests <= 0) return "—";
  const avg = totalUsd.div(pricedRequests);
  if (avg.isZero()) return "$0.00";
  if (avg.lessThan("0.001")) return "< $0.001";
  if (avg.lessThan("0.1")) return `$${avg.toFixed(3)}`;
  return `$${avg.toFixed(2)}`;
}

function formatBucketTick(ms: number, daily: boolean): string {
  return new Intl.DateTimeFormat(getIntlLocale(), {
    timeZone: "Asia/Shanghai",
    ...(daily
      ? { month: "2-digit", day: "2-digit" }
      : { hour: "2-digit", minute: "2-digit", hour12: false }),
  }).format(new Date(ms));
}

export default function OverviewPage(props: { data: AppDataContext }) {
  useI18n();
  const theme = useTheme<CssVarsTheme>();
  const { mode, systemMode } = useColorScheme();
  const resolvedScheme = (mode === "system" ? systemMode : mode) ?? "light";
  const palette =
    theme.colorSchemes?.[resolvedScheme]?.palette ?? theme.palette;
  const tallViewport = useMediaQuery("(min-height: 900px)", { noSsr: true });
  const shortViewport = useMediaQuery("(max-height: 820px)", { noSsr: true });
  const chartHeight = shortViewport ? 146 : tallViewport ? 204 : 176;
  const headerSlot = usePageHeaderSlot();
  const inRouter = useInRouterContext();

  const [period, setPeriod] = useState<StatsPeriod>("today");
  const [customDraftStart, setCustomDraftStart] = useState(() =>
    shanghaiDateOffset(-6),
  );
  const [customDraftEnd, setCustomDraftEnd] = useState(() =>
    shanghaiDateOffset(0),
  );
  const [appliedCustomRange, setAppliedCustomRange] = useState<{
    startDate: string;
    endDate: string;
  }>(() => ({
    startDate: shanghaiDateOffset(-6),
    endDate: shanghaiDateOffset(0),
  }));
  const [rightChartView, setRightChartView] = useState<"tokens" | "cost">(
    "tokens",
  );
  const [breakdownView, setBreakdownView] = useState<
    "model" | "provider" | "api_key"
  >("model");
  const [receiptOpen, setReceiptOpen] = useState(false);
  const [liveStats, setLiveStats] = useState<StatsLiveResponse | null>(null);

  const rangeKey =
    period === "custom"
      ? `${period}:${appliedCustomRange.startDate}:${appliedCustomRange.endDate}`
      : period;

  const loadOverview = useCallback(
    async (settings: ConnectionSettings) => ({
      rangeKey,
      overview: await loadStatsOverview(
        settings,
        period,
        period === "custom" ? appliedCustomRange : undefined,
      ),
    }),
    [appliedCustomRange, period, rangeKey],
  );

  const resource = useRemoteResource(
    props.data.settings,
    loadOverview,
    props.data.refreshKey,
  );

  useEffect(() => {
    if (!props.data.settings.adminToken.trim()) return;
    let cancelled = false;
    const poll = () => {
      void loadStatsLive(props.data.settings)
        .then((res) => {
          if (
            !cancelled &&
            res &&
            typeof res === "object" &&
            res.metrics &&
            typeof res.metrics.inflight_requests === "number"
          ) {
            setLiveStats(res);
          }
        })
        .catch(() => {});
    };
    poll();
    const timer = window.setInterval(poll, 15_000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [props.data.settings, props.data.refreshKey]);

  // Never show a previous period's figures while the newly selected period is loading.
  const overview: StatsOverviewResponse | null =
    resource.data?.rangeKey === rangeKey ? resource.data.overview : null;
  const loading = resource.loading || (!overview && !resource.error);

  const overviewPricing = useMemo(() => {
    if (!overview) return null;
    const legacy = calculateOverviewPricing(overview);
    if (
      overview.pricing.estimated_cost_usd !== undefined &&
      typeof overview.pricing.priced_requests === "number" &&
      typeof overview.pricing.unpriced_requests === "number"
    ) {
      return {
        ...legacy,
        totalUsd: new Decimal(overview.pricing.estimated_cost_usd),
        priceableRequests: overview.pricing.priced_requests,
        unpricedRequests: overview.pricing.unpriced_requests,
      };
    }
    return legacy;
  }, [overview]);

  interface NormalizedBreakdownRow {
    key: string;
    label: string;
    requests: number;
    failed: number | null;
    successRate: number | null;
    avgLatencyMs: number | null;
    cacheHitRate: number | null;
    inputTokens: number;
    outputTokens: number;
    totalTokens: number;
    costUsd: Decimal;
    pricedRequests: number;
    unpricedRequests: number;
    logsHref: string | null;
    anomalyLogsHref: string | null;
  }

  const breakdownRows = useMemo<NormalizedBreakdownRow[]>(() => {
    if (!overview) return [];
    const windowQuery = `&time_from_ms=${overview.window.from_ms}&time_to_ms=${overview.window.to_ms}`;
    const fromMetrics = (
      rows: StatsDimensionMetricsRow[],
      kind: "model" | "provider" | "api_key",
    ): NormalizedBreakdownRow[] =>
      rows.map((item) => {
        const key =
          kind === "model"
            ? `m:${item.model ?? "unknown"}`
            : kind === "provider"
              ? `p:${item.provider_id ?? "unknown"}`
              : `k:${item.api_key_id ?? 0}`;
        const label =
          kind === "model"
            ? item.model || t("未记录模型")
            : kind === "provider"
              ? item.provider_name ||
                (item.provider_id != null
                  ? `#${item.provider_id}`
                  : t("未知渠道"))
              : item.api_key_name ||
                (item.api_key_id != null ? `Key #${item.api_key_id}` : "—");
        const logsHref =
          kind === "model" && item.model
            ? `/logs?model=${encodeURIComponent(item.model)}${windowQuery}`
            : kind === "provider" && item.provider_id != null
              ? `/logs?provider_id=${item.provider_id}${windowQuery}`
              : kind === "api_key" && item.api_key_id != null && item.api_key_id > 0
                ? `/logs?api_key_id=${item.api_key_id}${windowQuery}`
                : null;
        return {
          key,
          label,
          requests: item.requests,
          failed: item.failed,
          successRate: item.requests > 0 ? item.success_rate : null,
          avgLatencyMs: item.requests > 0 ? item.avg_latency_ms : null,
          cacheHitRate: item.cache_hit_rate,
          inputTokens: item.input_tokens,
          outputTokens: item.output_tokens,
          totalTokens: item.total_tokens,
          costUsd: new Decimal(item.cost_usd || "0"),
          pricedRequests: item.priced_requests,
          unpricedRequests: item.unpriced_requests,
          logsHref,
          anomalyLogsHref:
            logsHref && item.failed > 0
              ? `${logsHref}&status_filter=anomaly`
              : null,
        };
      });

    if (breakdownView === "api_key") {
      return fromMetrics(overview.breakdown?.by_api_key ?? [], "api_key");
    }
    if (breakdownView === "model" && overview.breakdown?.model_metrics) {
      return fromMetrics(overview.breakdown.model_metrics, "model");
    }
    if (breakdownView === "provider" && overview.breakdown?.provider_metrics) {
      return fromMetrics(overview.breakdown.provider_metrics, "provider");
    }
    return aggregateUsageBreakdown(
      breakdownView === "model"
        ? overview.breakdown?.by_model
        : overview.breakdown?.by_provider,
      overview.pricing.versions ?? [],
      breakdownView,
    ).map((row) => {
      const tokens = totalUsageTokens(row.usage);
      const pricedRequests = Math.max(0, row.requestCount - row.unpricedRequests);
      const hitRate = cacheHitRate({
        usage_observed: true,
        input_tokens: row.usage.input_tokens,
        cache_read_input_tokens: row.usage.cache_read_input_tokens,
        cache_creation_input_tokens: row.usage.cache_creation_input_tokens,
      });
      return {
        key: row.key,
        label: row.label,
        requests: row.requestCount,
        failed: null,
        successRate: null,
        avgLatencyMs: null,
        cacheHitRate: hitRate,
        inputTokens: row.usage.input_tokens,
        outputTokens: row.usage.output_tokens,
        totalTokens: tokens,
        costUsd: row.costUsd,
        pricedRequests,
        unpricedRequests: row.unpricedRequests,
        logsHref:
          breakdownView === "model" && row.label
            ? `/logs?model=${encodeURIComponent(row.label)}${windowQuery}`
            : null,
        anomalyLogsHref: null,
      };
    });
  }, [breakdownView, overview]);

  const kpis = overview?.kpis;
  const usage = overview?.token_usage;
  const missingUsage =
    overview && usage
      ? Math.max(0, overview.kpis.requests - usage.usage_observed_requests)
      : 0;
  const allUsageMissing =
    !!overview &&
    overview.kpis.requests > 0 &&
    overview.token_usage.usage_observed_requests === 0;

  const successRate =
    kpis && kpis.requests > 0
      ? ((kpis.requests - kpis.failed) / kpis.requests) * 100
      : null;

  const overviewCacheHitRate = usage
    ? cacheHitRate({
        usage_observed: usage.usage_observed_requests > 0,
        input_tokens: usage.input_tokens,
        cache_read_input_tokens: usage.cache_read_input_tokens,
        cache_creation_input_tokens: usage.cache_creation_input_tokens,
      })
    : null;

  const points = overview?.series?.points ?? [];
  const daily = overview?.series?.interval_ms === 86_400_000;
  const hasCostSeries = useMemo(
    () => points.some((p) => p.cost_usd !== undefined),
    [points],
  );
  const effectiveRightChart =
    rightChartView === "cost" && hasCostSeries ? "cost" : "tokens";
  const xTimestamps = useMemo(
    () => points.map((p) => p.bucket_start_ms),
    [points],
  );
  const tickStep = Math.max(1, Math.ceil(points.length / 5));

  const anomalyLogsHref =
    overview && kpis && kpis.failed > 0
      ? `/logs?status_filter=anomaly&time_from_ms=${overview.window.from_ms}&time_to_ms=${overview.window.to_ms}`
      : null;

  const kpiCards: Array<{
    key: string;
    label: string;
    value: string;
    sub: ReactNode;
    title: string | undefined;
  }> = [
    {
      key: "requests",
      label: t("请求数"),
      value: kpis ? formatCompactInteger(kpis.requests) : "—",
      sub: !kpis ? (
        "—"
      ) : kpis.requests === 0 ? (
        t("暂无请求")
      ) : kpis.failed > 0 && anomalyLogsHref ? (
        <Stack
          direction="row"
          sx={{
            alignItems: "center",
            gap: 0.5,
            minWidth: 0,
            flexWrap: "nowrap",
          }}
        >
          <Box
            component="span"
            sx={{
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            }}
          >
            {t("成功率 {{rate}}%", {
              rate: (successRate ?? 0).toFixed(1),
            })}
          </Box>
          <Box component="span" aria-hidden="true">
            ·
          </Box>
          <Tooltip describeChild title={t("查看异常日志")}>
            {inRouter ? (
              <Button
                component={Link}
                to={anomalyLogsHref}
                variant="text"
                color="error"
                size="small"
                sx={{
                  minWidth: 0,
                  minHeight: 0,
                  px: 0.5,
                  py: 0.125,
                  fontSize: 11.5,
                  lineHeight: 1.3,
                  fontWeight: 600,
                  flexShrink: 0,
                }}
              >
                {t("失败 {{count}}", {
                  count: formatCompactInteger(kpis.failed),
                })}
              </Button>
            ) : (
              <Button
                href={anomalyLogsHref}
                variant="text"
                color="error"
                size="small"
                sx={{
                  minWidth: 0,
                  minHeight: 0,
                  px: 0.5,
                  py: 0.125,
                  fontSize: 11.5,
                  lineHeight: 1.3,
                  fontWeight: 600,
                  flexShrink: 0,
                }}
              >
                {t("失败 {{count}}", {
                  count: formatCompactInteger(kpis.failed),
                })}
              </Button>
            )}
          </Tooltip>
        </Stack>
      ) : (
        t("成功率 {{rate}}%", {
          rate: (successRate ?? 100).toFixed(1),
        })
      ),
      title: undefined,
    },
    {
      key: "tokens",
      label: "Token",
      value: !overview
        ? "—"
        : allUsageMissing
          ? "—"
          : formatCompactInteger(overview.token_usage.total_tokens),
      sub: !overview
        ? "—"
        : allUsageMissing
          ? t("{{count}} 次未观测用量", {
              count: formatCompactInteger(missingUsage),
            })
          : t("输入 {{input}} · 输出 {{output}}", {
              input: formatCompactInteger(overview.token_usage.input_tokens),
              output: formatCompactInteger(overview.token_usage.output_tokens),
            }),
      title:
        missingUsage > 0
          ? t("{{count}} 个请求未返回用量，图表仅显示已观测用量。", {
              count: formatCompactInteger(missingUsage),
            })
          : undefined,
    },
    {
      key: "cache",
      label: t("缓存命中率"),
      value:
        overviewCacheHitRate === null
          ? "—"
          : `${overviewCacheHitRate.toFixed(1)}%`,
      sub:
        usage && usage.usage_observed_requests > 0
          ? t("读取 {{read}}", {
              read: formatCompactInteger(usage.cache_read_input_tokens),
            })
          : overview && overview.kpis.requests > 0
            ? t("未观测用量")
            : "—",
      title: undefined as string | undefined,
    },
    {
      key: "cost",
      label: t("花费估算"),
      value:
        overviewPricing && overviewPricing.priceableRequests > 0
          ? formatUsdClean(
              overviewPricing.totalUsd,
              overviewPricing.priceableRequests,
              overviewPricing.unpricedRequests,
            )
          : "—",
      sub: !overviewPricing
        ? "—"
        : overviewPricing.unpricedRequests > 0
          ? t("{{count}} 次未定价", {
              count: formatCompactInteger(overviewPricing.unpricedRequests),
            })
          : overviewPricing.priceableRequests > 0
            ? t("均价 {{avg}} / 次", {
                avg: formatAvgUsd(
                  overviewPricing.totalUsd,
                  overviewPricing.priceableRequests,
                ),
              })
            : t("暂无计价数据"),
      title: overviewPricing
        ? t(
            "已计价 {{priced}} · 未定价 {{unpriced}} · 缺用量 {{missing}} · token 覆盖 {{coverage}}%",
            {
              priced: formatCompactInteger(overviewPricing.priceableRequests),
              unpriced: formatCompactInteger(overviewPricing.unpricedRequests),
              missing: formatCompactInteger(
                overviewPricing.usageMissingRequests,
              ),
              coverage: overviewPricing.tokenCoveragePercent
                .toDecimalPlaces(1)
                .toFixed(1),
            },
          )
        : undefined,
    },
  ];

  const commonChartSx = {
    "& .MuiChartsAxis-tickLabel": {
      fill: "var(--mui-palette-text-secondary) !important",
      fontSize: "11px !important",
      fontFamily:
        'ui-monospace, "Cascadia Code", SFMono-Regular, Consolas, monospace',
    },
    "& .MuiChartsGrid-line": {
      stroke: "var(--mui-palette-divider) !important",
      strokeWidth: 1,
    },
    [`& .${lineClasses.area}`]: {
      fillOpacity: 0.08,
      filter: "none",
    },
    [`& .${lineClasses.line}`]: {
      strokeWidth: 1.65,
    },
  } as const;

  const headerControls = (
    <Stack
      direction="row"
      sx={{ alignItems: "center", gap: 1.25, flexWrap: "wrap" }}
    >
      <Box
        role="group"
        aria-label={t("统计时间范围")}
        sx={{
          display: "inline-flex",
          alignItems: "center",
          gap: "2px",
          p: "2px",
          borderRadius: 1.5,
          border: "1px solid",
          borderColor: "divider",
          bgcolor: "background.paper",
        }}
      >
        {OVERVIEW_PERIODS.map((item) => {
          const active = item.value === period;
          return (
            <Button
              key={item.value}
              type="button"
              size="small"
              variant="text"
              aria-pressed={active}
              onClick={() => setPeriod(item.value)}
              sx={{
                minHeight: 24,
                height: 24,
                minWidth: 0,
                px: 1.25,
                py: 0,
                fontSize: 12,
                fontWeight: active ? 600 : 400,
                borderRadius: 1,
                bgcolor: active ? "action.selected" : "transparent",
                color: active ? "primary.main" : "text.secondary",
                "&:hover": {
                  bgcolor: active ? "action.selected" : "action.hover",
                  color: active ? "primary.main" : "text.primary",
                },
              }}
            >
              {t(item.label)}
            </Button>
          );
        })}
      </Box>
      {period === "custom" ? (
        <Stack
          component="form"
          direction="row"
          spacing={0.75}
          sx={{ alignItems: "center", flexWrap: "wrap" }}
          onSubmit={(event) => {
            event.preventDefault();
            if (
              customDraftStart &&
              customDraftEnd &&
              customDraftStart <= customDraftEnd
            ) {
              setAppliedCustomRange({
                startDate: customDraftStart,
                endDate: customDraftEnd,
              });
            }
          }}
        >
          <TextField
            size="small"
            type="date"
            label={t("开始日期")}
            value={customDraftStart}
            onChange={(e) => setCustomDraftStart(e.target.value)}
            slotProps={{
              inputLabel: { shrink: true },
              htmlInput: { max: customDraftEnd || undefined },
            }}
            sx={{ width: 148 }}
          />
          <TextField
            size="small"
            type="date"
            label={t("结束日期")}
            value={customDraftEnd}
            onChange={(e) => setCustomDraftEnd(e.target.value)}
            slotProps={{
              inputLabel: { shrink: true },
              htmlInput: { min: customDraftStart || undefined },
            }}
            sx={{ width: 148 }}
          />
          <Button
            type="submit"
            size="small"
            variant="contained"
            disabled={
              !customDraftStart ||
              !customDraftEnd ||
              customDraftStart > customDraftEnd
            }
          >
            {t("查询")}
          </Button>
        </Stack>
      ) : null}
      <Button
        type="button"
        variant="outlined"
        size="small"
        startIcon={<ReceiptLongOutlined />}
        onClick={() => setReceiptOpen(true)}
        sx={{ minHeight: 28, height: 28, px: 1.35, fontSize: 12 }}
      >
        {t("每日小票")}
      </Button>
    </Stack>
  );

  return (
    <Box
      sx={{
        flex: 1,
        minHeight: 0,
        display: "flex",
        flexDirection: "column",
        gap: 2.25,
      }}
    >
      {headerSlot ? (
        createPortal(headerControls, headerSlot)
      ) : (
        <Box
          sx={{
            flexShrink: 0,
            display: "flex",
            justifyContent: "flex-end",
          }}
        >
          {headerControls}
        </Box>
      )}

      {resource.error ? (
        <Alert
          severity="error"
          sx={{ flexShrink: 0 }}
          action={
            <Button
              color="inherit"
              size="small"
              variant="text"
              onClick={() => void resource.reload()}
            >
              {t("重试")}
            </Button>
          }
        >
          <Box>{resource.error}</Box>
          {overview ? (
            <Box sx={{ mt: 0.25 }}>{t("当前显示上次成功获取的数据。")}</Box>
          ) : null}
        </Alert>
      ) : null}

      {/* Row 1: 4 Breathable Pharos Bronze KPI Cards */}
      <Box
        sx={{
          flexShrink: 0,
          display: "grid",
          gridTemplateColumns: {
            xs: "repeat(2, minmax(0, 1fr))",
            md: "repeat(4, minmax(0, 1fr))",
          },
          gap: 2.25,
        }}
      >
        {kpiCards.map((item) => (
          <Paper
            key={item.key}
            variant="outlined"
            sx={{
              px: 2.75,
              py: 2.25,
              borderRadius: 2,
              display: "flex",
              flexDirection: "column",
              gap: 0.75,
            }}
          >
            <Typography
              variant="caption"
              color="text.secondary"
              sx={{ fontSize: "0.78rem", lineHeight: 1.3 }}
            >
              {item.label}
            </Typography>
            <Tooltip title={item.title ?? ""} disableHoverListener={!item.title}>
              <Typography
                component="div"
                sx={{
                  fontSize: "1.375rem",
                  fontWeight: 600,
                  letterSpacing: "-0.02em",
                  lineHeight: 1.2,
                  ...readingFontSx,
                }}
              >
                {loading ? <Skeleton width={72} /> : item.value}
              </Typography>
            </Tooltip>
            <Typography
              component="div"
              variant="caption"
              color="text.secondary"
              sx={{
                fontSize: 11.5,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {loading ? <Skeleton width={104} /> : item.sub}
            </Typography>
          </Paper>
        ))}
      </Box>

      {/* Row 2: Dual Wide, Airy Trend Panels (Prototype C 6:6 Split) */}
      <Grid container spacing={2.25} sx={{ flexShrink: 0 }}>
        <Grid size={{ xs: 12, lg: 6 }}>
          <Paper variant="outlined" sx={{ px: 2.75, py: 2.25, borderRadius: 2 }}>
            <Stack
              direction="row"
              sx={{
                alignItems: "center",
                justifyContent: "space-between",
                mb: 1.25,
                gap: 1.5,
              }}
            >
              <Typography component="h2" variant="h2" sx={{ fontSize: 14 }}>
                {t("请求趋势")}
              </Typography>
              <Stack direction="row" sx={{ gap: 1.75 }}>
                {(
                  [
                    [t("成功"), palette.success.main],
                    [t("失败"), palette.error.main],
                  ] as const
                ).map(([label, color]) => (
                  <Stack
                    key={label}
                    direction="row"
                    sx={{ alignItems: "center", gap: 0.6 }}
                  >
                    <Box
                      sx={{
                        width: 7,
                        height: 7,
                        borderRadius: "2px",
                        bgcolor: color,
                      }}
                    />
                    <Typography variant="caption" color="text.secondary">
                      {label}
                    </Typography>
                  </Stack>
                ))}
              </Stack>
            </Stack>
            {loading ? (
              <Skeleton variant="rounded" height={chartHeight} />
            ) : points.length > 0 ? (
              <BarChart
                skipAnimation
                hideLegend
                height={chartHeight}
                margin={{ top: 10, right: 10, bottom: 4, left: 2 }}
                grid={{ horizontal: true }}
                xAxis={[
                  {
                    scaleType: "band",
                    data: xTimestamps,
                    valueFormatter: (value: number) =>
                      formatBucketTick(value, daily),
                    categoryGapRatio: 0.66,
                    tickInterval: (_v, index) => index % tickStep === 0,
                    disableLine: true,
                    disableTicks: true,
                  },
                ]}
                yAxis={[
                  {
                    width: 34,
                    tickNumber: 4,
                    disableLine: true,
                    disableTicks: true,
                    valueFormatter: formatCompactInteger,
                  },
                ]}
                series={[
                  {
                    data: points.map((p) => p.request_success),
                    label: t("成功"),
                    stack: "req",
                    color: palette.success.main,
                    valueFormatter: (v: number | null) =>
                      v == null ? "—" : formatCompactInteger(v),
                  },
                  {
                    data: points.map((p) => p.request_failed),
                    label: t("失败"),
                    stack: "req",
                    color: palette.error.main,
                    valueFormatter: (v: number | null) =>
                      v == null ? "—" : formatCompactInteger(v),
                  },
                ]}
                borderRadius={2}
                sx={commonChartSx}
              />
            ) : (
              <Box
                sx={{
                  height: chartHeight,
                  display: "grid",
                  placeItems: "center",
                  color: "text.secondary",
                  fontSize: 12.5,
                }}
              >
                {overview && !overview.series
                  ? t("当前后端未提供趋势数据，仍显示汇总指标。")
                  : t("暂无数据")}
              </Box>
            )}
          </Paper>
        </Grid>

        <Grid size={{ xs: 12, lg: 6 }}>
          <Paper variant="outlined" sx={{ px: 2.75, py: 2.25, borderRadius: 2 }}>
            <Stack
              direction="row"
              sx={{
                alignItems: "center",
                justifyContent: "space-between",
                mb: 1.25,
                gap: 1.25,
                flexWrap: "wrap",
              }}
            >
              <Stack direction="row" sx={{ alignItems: "center", gap: 1 }}>
                <Typography component="h2" variant="h2" sx={{ fontSize: 14 }}>
                  {effectiveRightChart === "cost"
                    ? t("费用趋势 (USD)")
                    : t("用量趋势")}
                </Typography>
                {missingUsage > 0 ? (
                  <Tooltip
                    title={t(
                      "{{count}} 个请求未返回用量，图表仅显示已观测用量。",
                      { count: formatCompactInteger(missingUsage) },
                    )}
                  >
                    <Typography
                      component="span"
                      role="status"
                      variant="caption"
                      color="warning.main"
                      sx={{ fontSize: 11.5 }}
                    >
                      {t("{{count}} 次未观测", {
                        count: formatCompactInteger(missingUsage),
                      })}
                    </Typography>
                  </Tooltip>
                ) : null}
              </Stack>

              <Stack
                direction="row"
                sx={{ alignItems: "center", gap: 1.5, flexWrap: "wrap" }}
              >
                {effectiveRightChart === "tokens" ? (
                  <Stack direction="row" sx={{ gap: 1.5, flexWrap: "wrap" }}>
                    {(
                      [
                        [t("输入"), palette.info.main],
                        [t("缓存读取"), palette.secondary.main],
                        [t("缓存写入"), palette.warning.main],
                        [t("输出"), palette.primary.main],
                      ] as const
                    ).map(([label, color]) => (
                      <Stack
                        key={label}
                        direction="row"
                        sx={{ alignItems: "center", gap: 0.5 }}
                      >
                        <Box
                          sx={{
                            width: 7,
                            height: 7,
                            borderRadius: "2px",
                            bgcolor: color,
                          }}
                        />
                        <Typography variant="caption" color="text.secondary">
                          {label}
                        </Typography>
                      </Stack>
                    ))}
                  </Stack>
                ) : (
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={readingFontSx}
                  >
                    {overviewPricing && overviewPricing.priceableRequests > 0
                      ? formatUsdClean(
                          overviewPricing.totalUsd,
                          overviewPricing.priceableRequests,
                          overviewPricing.unpricedRequests,
                        )
                      : "—"}
                  </Typography>
                )}

                {hasCostSeries ? (
                  <Box
                    role="group"
                    sx={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: "2px",
                      p: "2px",
                      borderRadius: 1.5,
                      border: "1px solid",
                      borderColor: "divider",
                      bgcolor: "background.paper",
                    }}
                  >
                    {(
                      [
                        ["tokens", "Token"],
                        ["cost", t("花费")],
                      ] as const
                    ).map(([key, label]) => {
                      const active = effectiveRightChart === key;
                      return (
                        <Button
                          key={key}
                          type="button"
                          size="small"
                          variant="text"
                          aria-pressed={active}
                          onClick={() => setRightChartView(key)}
                          sx={{
                            minHeight: 22,
                            height: 22,
                            minWidth: 0,
                            px: 1.1,
                            py: 0,
                            fontSize: 11.5,
                            fontWeight: active ? 600 : 400,
                            borderRadius: 1,
                            bgcolor: active ? "action.selected" : "transparent",
                            color: active ? "primary.main" : "text.secondary",
                            "&:hover": {
                              bgcolor: active ? "action.selected" : "action.hover",
                              color: active ? "primary.main" : "text.primary",
                            },
                          }}
                        >
                          {label}
                        </Button>
                      );
                    })}
                  </Box>
                ) : null}
              </Stack>
            </Stack>

            {loading ? (
              <Skeleton variant="rounded" height={chartHeight} />
            ) : points.length > 0 ? (
              effectiveRightChart === "tokens" ? (
                <LineChart
                  skipAnimation
                  hideLegend
                  height={chartHeight}
                  margin={{ top: 10, right: 18, bottom: 4, left: 2 }}
                  grid={{ horizontal: true }}
                  xAxis={[
                    {
                      scaleType: "point",
                      data: xTimestamps,
                      valueFormatter: (value: number) =>
                        formatBucketTick(value, daily),
                      tickInterval: (_v, index) => index % tickStep === 0,
                      disableLine: true,
                      disableTicks: true,
                    },
                  ]}
                  yAxis={[
                    {
                      width: 42,
                      tickNumber: 4,
                      disableLine: true,
                      disableTicks: true,
                      valueFormatter: formatCompactInteger,
                    },
                  ]}
                  series={[
                    {
                      data: points.map((p) =>
                        usageSeriesValue(p, p.input_tokens),
                      ),
                      label: t("输入"),
                      color: palette.info.main,
                      area: true,
                      curve: "monotoneX",
                      showMark: false,
                      valueFormatter: (v: number | null) =>
                        v == null ? "—" : formatCompactInteger(v),
                    },
                    {
                      data: points.map((p) =>
                        usageSeriesValue(p, p.cache_read_input_tokens),
                      ),
                      label: t("缓存读取"),
                      color: palette.secondary.main,
                      area: true,
                      curve: "monotoneX",
                      showMark: false,
                      valueFormatter: (v: number | null) =>
                        v == null ? "—" : formatCompactInteger(v),
                    },
                    {
                      data: points.map((p) =>
                        usageSeriesValue(p, p.cache_creation_input_tokens),
                      ),
                      label: t("缓存写入"),
                      color: palette.warning.main,
                      area: true,
                      curve: "monotoneX",
                      showMark: false,
                      valueFormatter: (v: number | null) =>
                        v == null ? "—" : formatCompactInteger(v),
                    },
                    {
                      data: points.map((p) =>
                        usageSeriesValue(p, p.output_tokens),
                      ),
                      label: t("输出"),
                      color: palette.primary.main,
                      area: true,
                      curve: "monotoneX",
                      showMark: false,
                      valueFormatter: (v: number | null) =>
                        v == null ? "—" : formatCompactInteger(v),
                    },
                  ]}
                  sx={commonChartSx}
                />
              ) : (
                <LineChart
                  skipAnimation
                  hideLegend
                  height={chartHeight}
                  margin={{ top: 10, right: 18, bottom: 4, left: 2 }}
                  grid={{ horizontal: true }}
                  xAxis={[
                    {
                      scaleType: "point",
                      data: xTimestamps,
                      valueFormatter: (value: number) =>
                        formatBucketTick(value, daily),
                      tickInterval: (_v, index) => index % tickStep === 0,
                      disableLine: true,
                      disableTicks: true,
                    },
                  ]}
                  yAxis={[
                    {
                      width: 46,
                      tickNumber: 4,
                      disableLine: true,
                      disableTicks: true,
                      valueFormatter: (v: number) =>
                        v === 0
                          ? "$0"
                          : v < 0.01
                            ? `$${v.toFixed(3)}`
                            : `$${v.toFixed(2)}`,
                    },
                  ]}
                  series={[
                    {
                      data: points.map(costSeriesValue),
                      label: t("费用 (USD)"),
                      color: palette.primary.main,
                      area: true,
                      curve: "monotoneX",
                      showMark: false,
                      valueFormatter: (v: number | null) =>
                        v == null
                          ? "—"
                          : v > 0 && v < 0.0001
                            ? "< $0.0001"
                            : `$${v.toFixed(4)}`,
                    },
                  ]}
                  sx={commonChartSx}
                />
              )
            ) : (
              <Box
                sx={{
                  height: chartHeight,
                  display: "grid",
                  placeItems: "center",
                  color: "text.secondary",
                  fontSize: 12.5,
                }}
              >
                {overview && !overview.series
                  ? t("当前后端未提供趋势数据，仍显示汇总指标。")
                  : t("暂无数据")}
              </Box>
            )}
          </Paper>
        </Grid>
      </Grid>

      {/* Row 3: Calm 2-Column Bottom Deck (Usage Breakdown + Channel & Live Status) */}
      <Grid
        container
        spacing={2.25}
        sx={{ flex: 1, minHeight: 164, alignItems: "stretch" }}
      >
        <Grid
          size={{ xs: 12, lg: 8 }}
          sx={{ display: "flex", minHeight: 164 }}
        >
          <Paper
            variant="outlined"
            sx={{
              flex: 1,
              minWidth: 0,
              display: "flex",
              flexDirection: "column",
              overflow: "hidden",
              px: 2.75,
              pt: 2.25,
              pb: 1.5,
              borderRadius: 2,
            }}
          >
            <Stack
              direction="row"
              sx={{
                flexShrink: 0,
                alignItems: "center",
                justifyContent: "space-between",
                mb: 1.25,
                gap: 1.5,
                flexWrap: "wrap",
              }}
            >
              <Typography component="h2" variant="h2" sx={{ fontSize: 14 }}>
                {t("用量分布")}
              </Typography>
              <Box
                role="group"
                aria-label={t("用量分布维度")}
                sx={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: "2px",
                  p: "2px",
                  borderRadius: 1.5,
                  border: "1px solid",
                  borderColor: "divider",
                  bgcolor: "background.paper",
                }}
              >
                {(
                  [
                    ["model", t("按模型")],
                    ["provider", t("按渠道")],
                    ["api_key", t("按 API Key")],
                  ] as const
                ).map(([key, label]) => {
                  const active = breakdownView === key;
                  return (
                    <Button
                      key={key}
                      type="button"
                      size="small"
                      variant="text"
                      aria-pressed={active}
                      onClick={() => setBreakdownView(key)}
                      sx={{
                        minHeight: 22,
                        height: 22,
                        minWidth: 0,
                        px: 1.15,
                        py: 0,
                        fontSize: 12,
                        fontWeight: active ? 600 : 400,
                        borderRadius: 1,
                        color: active ? "primary.main" : "text.secondary",
                        bgcolor: active ? "action.selected" : "transparent",
                        "&:hover": {
                          bgcolor: active ? "action.selected" : "action.hover",
                          color: active ? "primary.main" : "text.primary",
                        },
                      }}
                    >
                      {label}
                    </Button>
                  );
                })}
              </Box>
            </Stack>

            {loading ? (
              <Stack spacing={1.25} sx={{ py: 1 }}>
                <Skeleton height={28} />
                <Skeleton height={28} />
                <Skeleton height={28} />
              </Stack>
            ) : breakdownRows.length === 0 ? (
              <Box
                sx={{
                  flex: 1,
                  display: "grid",
                  placeItems: "center",
                  color: "text.secondary",
                  fontSize: 12.5,
                }}
              >
                {kpis && kpis.requests === 0
                  ? t("该时间范围内暂无请求记录")
                  : t("暂无用量明细")}
              </Box>
            ) : (
              <TableContainer sx={{ flex: 1, minHeight: 0, overflowY: "auto" }}>
                <Table size="small" stickyHeader aria-label={t("用量分布")}>
                  <TableHead>
                    <TableRow>
                      <TableCell
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          pl: 0,
                          bgcolor: "background.paper",
                        }}
                      >
                        {breakdownView === "model"
                          ? t("模型")
                          : breakdownView === "provider"
                            ? t("渠道")
                            : t("API Key")}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          bgcolor: "background.paper",
                        }}
                      >
                        {t("请求 / 成功率")}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          bgcolor: "background.paper",
                        }}
                      >
                        {t("平均延迟")}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          bgcolor: "background.paper",
                        }}
                      >
                        {t("缓存命中")}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          bgcolor: "background.paper",
                        }}
                      >
                        Token
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          bgcolor: "background.paper",
                        }}
                      >
                        {t("花费")}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          fontSize: 12,
                          color: "text.secondary",
                          fontWeight: 500,
                          pr: 0,
                          bgcolor: "background.paper",
                        }}
                      >
                        {t("日志")}
                      </TableCell>
                    </TableRow>
                  </TableHead>
                  <TableBody>
                    {breakdownRows.map((row) => {
                      const allUnpriced =
                        row.pricedRequests === 0 && row.unpricedRequests > 0;
                      return (
                        <TableRow
                          key={row.key}
                          hover
                          sx={{ "&:last-child td": { borderBottom: 0 } }}
                        >
                          <TableCell
                            sx={{
                              py: 1.25,
                              pl: 0,
                              fontSize: 13,
                              fontWeight: 500,
                            }}
                          >
                            {row.label}
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{
                              py: 1.25,
                              fontSize: 12.5,
                              color: "text.secondary",
                              ...readingFontSx,
                            }}
                          >
                            {formatCompactInteger(row.requests)}
                            {row.successRate !== null
                              ? ` (${row.successRate.toFixed(1)}%)`
                              : ""}
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{
                              py: 1.25,
                              fontSize: 12.5,
                              color: "text.secondary",
                              ...readingFontSx,
                            }}
                          >
                            {row.avgLatencyMs !== null
                              ? formatMs(row.avgLatencyMs)
                              : "—"}
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{
                              py: 1.25,
                              fontSize: 12.5,
                              color: "text.secondary",
                              ...readingFontSx,
                            }}
                          >
                            {row.cacheHitRate !== null
                              ? `${row.cacheHitRate.toFixed(1)}%`
                              : "—"}
                          </TableCell>
                          <TableCell
                            align="right"
                            title={`${t("输入")}: ${formatCompactInteger(row.inputTokens)} · ${t("输出")}: ${formatCompactInteger(row.outputTokens)}`}
                            sx={{
                              py: 1.25,
                              fontSize: 12.5,
                              color: "text.secondary",
                              ...readingFontSx,
                            }}
                          >
                            {formatCompactInteger(row.totalTokens)}
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{
                              py: 1.25,
                              fontSize: 13,
                              fontWeight: 600,
                              ...readingFontSx,
                              color: allUnpriced
                                ? "text.secondary"
                                : "text.primary",
                            }}
                          >
                            {formatUsdClean(
                              row.costUsd,
                              row.pricedRequests,
                              row.unpricedRequests,
                            )}
                          </TableCell>
                          <TableCell align="right" sx={{ py: 1.25, pr: 0 }}>
                            {row.logsHref ? (
                              <Stack
                                direction="row"
                                spacing={0.5}
                                sx={{
                                  justifyContent: "flex-end",
                                  alignItems: "center",
                                  whiteSpace: "nowrap",
                                }}
                              >
                                {row.anomalyLogsHref &&
                                row.failed !== null &&
                                row.failed > 0 ? (
                                  <Tooltip describeChild title={t("查看异常日志")}>
                                    {inRouter ? (
                                      <Button
                                        component={Link}
                                        to={row.anomalyLogsHref}
                                        variant="text"
                                        color="error"
                                        size="small"
                                        sx={{
                                          minWidth: 0,
                                          px: 0.75,
                                          fontSize: 12,
                                        }}
                                      >
                                        {t("失败 {{count}}", {
                                          count: formatCompactInteger(
                                            row.failed,
                                          ),
                                        })}
                                      </Button>
                                    ) : (
                                      <Button
                                        href={row.anomalyLogsHref}
                                        variant="text"
                                        color="error"
                                        size="small"
                                        sx={{
                                          minWidth: 0,
                                          px: 0.75,
                                          fontSize: 12,
                                        }}
                                      >
                                        {t("失败 {{count}}", {
                                          count: formatCompactInteger(
                                            row.failed,
                                          ),
                                        })}
                                      </Button>
                                    )}
                                  </Tooltip>
                                ) : null}
                                {inRouter ? (
                                  <Button
                                    component={Link}
                                    to={row.logsHref}
                                    variant="text"
                                    size="small"
                                    endIcon={
                                      <OpenInNewOutlined fontSize="inherit" />
                                    }
                                    sx={{ minWidth: 0, px: 0.75, fontSize: 12 }}
                                  >
                                    {t("明细")}
                                  </Button>
                                ) : (
                                  <Button
                                    href={row.logsHref}
                                    variant="text"
                                    size="small"
                                    endIcon={
                                      <OpenInNewOutlined fontSize="inherit" />
                                    }
                                    sx={{ minWidth: 0, px: 0.75, fontSize: 12 }}
                                  >
                                    {t("明细")}
                                  </Button>
                                )}
                              </Stack>
                            ) : (
                              "—"
                            )}
                          </TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
              </TableContainer>
            )}
          </Paper>
        </Grid>

        {/* Right Card: Calm Channel Health & Live Readings (Prototype C StatusMark Panel) */}
        <Grid
          size={{ xs: 12, lg: 4 }}
          sx={{ display: "flex", minHeight: 164 }}
        >
          <Paper
            variant="outlined"
            sx={{
              flex: 1,
              minWidth: 0,
              px: 2.75,
              py: 2.25,
              borderRadius: 2,
              display: "flex",
              flexDirection: "column",
              justifyContent: "space-between",
              gap: 2,
            }}
          >
            <Box>
              <Stack
                direction="row"
                sx={{
                  alignItems: "center",
                  justifyContent: "space-between",
                  mb: 1.75,
                  gap: 1,
                }}
              >
                <Typography component="h2" variant="h2" sx={{ fontSize: 14 }}>
                  {t("渠道健康")}
                </Typography>
                {inRouter ? (
                  <Button
                    component={Link}
                    to="/upstreams"
                    variant="text"
                    size="small"
                    sx={{
                      minHeight: 24,
                      minWidth: 0,
                      px: 0.75,
                      fontSize: 12,
                      color: "text.secondary",
                    }}
                  >
                    {t("上游")}
                  </Button>
                ) : null}
              </Stack>

              <Stack spacing={1.35}>
                <Stack
                  direction="row"
                  sx={{
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 1.5,
                  }}
                >
                  <Typography variant="body2" color="text.secondary">
                    {t("状态")}
                  </Typography>
                  <Stack
                    direction="row"
                    spacing={1.25}
                    sx={{ alignItems: "center", flexWrap: "wrap" }}
                  >
                    <Stack
                      direction="row"
                      spacing={0.5}
                      sx={{ alignItems: "center", color: "success.main" }}
                    >
                      <CheckCircleOutlineOutlined sx={{ fontSize: 14 }} />
                      <Typography
                        variant="caption"
                        sx={{ fontWeight: 500, color: "success.main" }}
                      >
                        {t("正常 {{count}}", {
                          count: overview?.service_health.healthy ?? 0,
                        })}
                      </Typography>
                    </Stack>
                    {(overview?.service_health.warning ?? 0) > 0 ? (
                      <Stack
                        direction="row"
                        spacing={0.5}
                        sx={{ alignItems: "center", color: "warning.main" }}
                      >
                        <RadioButtonCheckedOutlined sx={{ fontSize: 14 }} />
                        <Typography
                          variant="caption"
                          sx={{ fontWeight: 500, color: "warning.main" }}
                        >
                          {t("降级 {{count}}", {
                            count: overview?.service_health.warning ?? 0,
                          })}
                        </Typography>
                      </Stack>
                    ) : null}
                    {(overview?.service_health.error ?? 0) > 0 ? (
                      <Stack
                        direction="row"
                        spacing={0.5}
                        sx={{ alignItems: "center", color: "error.main" }}
                      >
                        <ErrorOutlineOutlined sx={{ fontSize: 14 }} />
                        <Typography
                          variant="caption"
                          sx={{ fontWeight: 500, color: "error.main" }}
                        >
                          {t("异常 {{count}}", {
                            count: overview?.service_health.error ?? 0,
                          })}
                        </Typography>
                      </Stack>
                    ) : null}
                  </Stack>
                </Stack>

                {overview?.service_health.upstream_keys_available !==
                undefined ? (
                  <Stack
                    direction="row"
                    sx={{
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 1.5,
                    }}
                  >
                    <Typography variant="body2" color="text.secondary">
                      {t("凭据数")}
                    </Typography>
                    <Typography
                      variant="body2"
                      sx={{ fontWeight: 500, ...readingFontSx }}
                    >
                      {overview.service_health.upstream_keys_available} /{" "}
                      {overview.service_health.upstream_keys_enabled}
                    </Typography>
                  </Stack>
                ) : null}

                <Stack
                  direction="row"
                  sx={{
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 1.5,
                  }}
                >
                  <Typography variant="body2" color="text.secondary">
                    {t("平均延迟")} / P95
                  </Typography>
                  <Typography
                    variant="body2"
                    sx={{ fontWeight: 500, ...readingFontSx }}
                  >
                    {kpis && kpis.requests > 0
                      ? formatMs(kpis.avg_latency_ms)
                      : "—"}
                    {" / "}
                    {kpis?.p95_latency_ms != null
                      ? formatMs(kpis.p95_latency_ms)
                      : "—"}
                  </Typography>
                </Stack>

                {liveStats ? (
                  <Stack
                    direction="row"
                    sx={{
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 1.5,
                    }}
                  >
                    <Typography variant="body2" color="text.secondary">
                      {t("进行中")}
                    </Typography>
                    <Typography
                      variant="body2"
                      sx={{ fontWeight: 500, ...readingFontSx }}
                    >
                      {liveStats.metrics.inflight_requests}
                      {liveStats.metrics.live_rpm !== undefined
                        ? ` · ${liveStats.metrics.live_rpm} RPM`
                        : ""}
                      {liveStats.metrics.live_tpm !== undefined
                        ? ` · ${formatCompactInteger(liveStats.metrics.live_tpm)} TPM`
                        : ""}
                      {liveStats.active_sessions !== undefined
                        ? ` · ${t("会话")} ${liveStats.active_sessions}`
                        : ""}
                    </Typography>
                  </Stack>
                ) : null}
              </Stack>
            </Box>

            {inRouter ? (
              <Stack
                direction="row"
                spacing={1}
                sx={{
                  pt: 1.5,
                  borderTop: "1px solid",
                  borderColor: "divider",
                }}
              >
                <Button
                  component={Link}
                  to="/models/aliases"
                  variant="outlined"
                  size="small"
                  fullWidth
                  sx={{ minHeight: 28, fontSize: 12 }}
                >
                  {t("模型规则")}
                </Button>
                <Button
                  component={Link}
                  to="/logs"
                  variant="outlined"
                  size="small"
                  fullWidth
                  sx={{ minHeight: 28, fontSize: 12 }}
                >
                  {t("日志")}
                </Button>
              </Stack>
            ) : null}
          </Paper>
        </Grid>
      </Grid>

      {receiptOpen ? (
        <ReceiptDialog
          settings={props.data.settings}
          onClose={() => setReceiptOpen(false)}
        />
      ) : null}
    </Box>
  );
}
