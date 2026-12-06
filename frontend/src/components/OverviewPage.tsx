import type { AppDataContext } from "@/App";
import { usePageHeaderSlot } from "@/App";
import { loadStatsOverview } from "@/lib/api";
import { formatCompactInteger } from "@/lib/format";
import { getIntlLocale, t, useI18n } from "@/lib/i18n";
import { cacheHitRate } from "@/lib/logMetrics";
import {
  aggregateUsageBreakdown,
  calculateOverviewPricing,
  totalUsageTokens,
} from "@/lib/pricing";
import type {
  ConnectionSettings,
  StatsOverviewResponse,
  StatsPeriod,
  StatsSeriesPoint,
} from "@/lib/types";
import { useRemoteResource } from "@/lib/useRemoteResource";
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
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import useMediaQuery from "@mui/material/useMediaQuery";
import { BarChart } from "@mui/x-charts/BarChart";
import { LineChart, lineClasses } from "@mui/x-charts/LineChart";
import Decimal from "decimal.js-light";
import { useCallback, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { ReceiptDialog } from "./console/ReceiptDialog";

const OVERVIEW_PERIODS: ReadonlyArray<{ value: StatsPeriod; label: string }> = [
  { value: "today", label: "今天" },
  { value: "24h", label: "近 24 小时" },
  { value: "week", label: "近 7 天" },
  { value: "month", label: "近 30 天" },
];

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
  const tallViewport = useMediaQuery("(min-height: 960px)", { noSsr: true });
  const chartHeight = tallViewport ? 190 : 155;
  const headerSlot = usePageHeaderSlot();

  const [period, setPeriod] = useState<StatsPeriod>("today");
  const [breakdownView, setBreakdownView] = useState<"model" | "provider">(
    "model",
  );
  const [receiptOpen, setReceiptOpen] = useState(false);

  const loadOverview = useCallback(
    async (settings: ConnectionSettings) => ({
      period,
      overview: await loadStatsOverview(settings, period),
    }),
    [period],
  );

  const resource = useRemoteResource(
    props.data.settings,
    loadOverview,
    props.data.refreshKey,
  );

  // Never show a previous period's figures while the newly selected period is loading.
  const overview: StatsOverviewResponse | null =
    resource.data?.period === period ? resource.data.overview : null;
  const loading = resource.loading || (!overview && !resource.error);

  const overviewPricing = useMemo(
    () => (overview ? calculateOverviewPricing(overview) : null),
    [overview],
  );

  const breakdownRows = useMemo(
    () =>
      aggregateUsageBreakdown(
        breakdownView === "model"
          ? overview?.breakdown?.by_model
          : overview?.breakdown?.by_provider,
        overview?.pricing.versions ?? [],
        breakdownView,
      ),
    [breakdownView, overview],
  );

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
  const xTimestamps = useMemo(
    () => points.map((p) => p.bucket_start_ms),
    [points],
  );

  const kpiCards = [
    {
      key: "requests",
      label: t("请求数"),
      value: kpis ? formatCompactInteger(kpis.requests) : "—",
      sub: !kpis
        ? "—"
        : kpis.requests === 0
          ? t("暂无请求")
          : kpis.failed > 0
            ? t("成功率 {{rate}}% · 失败 {{failed}}", {
                rate: (successRate ?? 0).toFixed(1),
                failed: formatCompactInteger(kpis.failed),
              })
            : t("成功率 {{rate}}%", {
                rate: (successRate ?? 100).toFixed(1),
              }),
      title: undefined as string | undefined,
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

  const headerControls = (
    <Stack
      direction="row"
      sx={{ alignItems: "center", gap: 1, flexWrap: "wrap" }}
    >
      <Box
        role="group"
        aria-label={t("统计时间范围")}
        sx={{
          display: "inline-flex",
          alignItems: "center",
          gap: 0.25,
          p: 0.375,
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
                minWidth: 0,
                px: 1.125,
                py: 0.25,
                fontSize: 12,
                fontWeight: active ? 600 : 400,
                borderRadius: 1,
                bgcolor: active ? "action.selected" : "transparent",
                color: active ? "text.primary" : "text.secondary",
                "&:hover": {
                  bgcolor: active ? "action.selected" : "action.hover",
                  color: "text.primary",
                },
              }}
            >
              {t(item.label)}
            </Button>
          );
        })}
      </Box>
      <Button
        type="button"
        variant="outlined"
        startIcon={<ReceiptLongOutlined />}
        onClick={() => setReceiptOpen(true)}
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
        gap: 1.5,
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

      {/* 4 uniform, quiet personal-use KPI cards */}
      <Box
        sx={{
          flexShrink: 0,
          display: "grid",
          gridTemplateColumns: {
            xs: "repeat(2, minmax(0, 1fr))",
            md: "repeat(4, minmax(0, 1fr))",
          },
          gap: 1.5,
        }}
      >
        {kpiCards.map((item) => (
          <Paper
            key={item.key}
            variant="outlined"
            sx={{
              px: 2,
              py: 1.5,
              borderRadius: 2,
              display: "flex",
              flexDirection: "column",
              gap: 0.375,
            }}
          >
            <Typography variant="caption" color="text.secondary">
              {item.label}
            </Typography>
            <Tooltip title={item.title ?? ""} disableHoverListener={!item.title}>
              <Typography
                component="div"
                sx={{
                  fontSize: 20,
                  fontWeight: 700,
                  letterSpacing: "-0.02em",
                  lineHeight: 1.25,
                }}
              >
                {loading ? <Skeleton width={60} /> : item.value}
              </Typography>
            </Tooltip>
            <Typography
              variant="caption"
              color="text.secondary"
              sx={{
                fontSize: 11.5,
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {loading ? <Skeleton width={96} /> : item.sub}
            </Typography>
          </Paper>
        ))}
      </Box>

      {/* Twin light, single-purpose charts side-by-side */}
      <Grid container spacing={1.5} sx={{ flexShrink: 0 }}>
        <Grid size={{ xs: 12, lg: 6 }}>
          <Paper variant="outlined" sx={{ px: 2.25, py: 1.75, borderRadius: 2 }}>
            <Stack
              direction="row"
              sx={{
                alignItems: "center",
                justifyContent: "space-between",
                mb: 0.75,
                gap: 1,
              }}
            >
              <Typography component="h2" variant="h2" sx={{ fontSize: 13.5 }}>
                {t("请求趋势")}
              </Typography>
              <Stack direction="row" sx={{ gap: 1.5 }}>
                {(
                  [
                    [t("成功"), palette.success.main],
                    [t("失败"), palette.error.main],
                  ] as const
                ).map(([label, color]) => (
                  <Stack
                    key={label}
                    direction="row"
                    sx={{ alignItems: "center", gap: 0.5 }}
                  >
                    <Box
                      sx={{
                        width: 6,
                        height: 6,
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
                margin={{ top: 8, right: 8, bottom: 4, left: 4 }}
                grid={{ horizontal: true }}
                xAxis={[
                  {
                    scaleType: "band",
                    data: xTimestamps,
                    valueFormatter: (value: number) =>
                      formatBucketTick(value, daily),
                    categoryGapRatio: 0.65,
                    disableTicks: true,
                    tickLabelStyle: { fontSize: 11 },
                  },
                ]}
                yAxis={[
                  {
                    width: 32,
                    disableLine: true,
                    disableTicks: true,
                    tickLabelStyle: { fontSize: 11 },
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
          <Paper variant="outlined" sx={{ px: 2.25, py: 1.75, borderRadius: 2 }}>
            <Stack
              direction="row"
              sx={{
                alignItems: "center",
                justifyContent: "space-between",
                mb: 0.75,
                gap: 1,
                flexWrap: "wrap",
              }}
            >
              <Stack direction="row" sx={{ alignItems: "center", gap: 1 }}>
                <Typography component="h2" variant="h2" sx={{ fontSize: 13.5 }}>
                  {t("用量趋势")}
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
              <Stack direction="row" sx={{ gap: 1.5, flexWrap: "wrap" }}>
                {(
                  [
                    [t("输入"), palette.primary.main],
                    [t("缓存读取"), palette.warning.main],
                    [t("缓存写入"), palette.secondary.main],
                    [t("输出"), palette.success.main],
                  ] as const
                ).map(([label, color]) => (
                  <Stack
                    key={label}
                    direction="row"
                    sx={{ alignItems: "center", gap: 0.5 }}
                  >
                    <Box
                      sx={{
                        width: 6,
                        height: 6,
                        borderRadius: "50%",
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
              <LineChart
                skipAnimation
                hideLegend
                height={chartHeight}
                margin={{ top: 8, right: 8, bottom: 4, left: 4 }}
                grid={{ horizontal: true }}
                xAxis={[
                  {
                    scaleType: "point",
                    data: xTimestamps,
                    valueFormatter: (value: number) =>
                      formatBucketTick(value, daily),
                    disableTicks: true,
                    tickLabelStyle: { fontSize: 11 },
                  },
                ]}
                yAxis={[
                  {
                    width: 42,
                    disableLine: true,
                    disableTicks: true,
                    tickLabelStyle: { fontSize: 11 },
                    valueFormatter: formatCompactInteger,
                  },
                ]}
                series={[
                  {
                    data: points.map((p) => usageSeriesValue(p, p.input_tokens)),
                    label: t("输入"),
                    color: palette.primary.main,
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
                    color: palette.warning.main,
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
                    color: palette.secondary.main,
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
                    color: palette.success.main,
                    curve: "monotoneX",
                    showMark: false,
                    valueFormatter: (v: number | null) =>
                      v == null ? "—" : formatCompactInteger(v),
                  },
                ]}
                sx={{
                  [`& .${lineClasses.line}`]: { strokeWidth: 1.75 },
                }}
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
      </Grid>

      {/* Viewport-filling breakdown card — scrolls smoothly inside TableContainer */}
      <Paper
        variant="outlined"
        sx={{
          flex: 1,
          minHeight: 180,
          display: "flex",
          flexDirection: "column",
          overflow: "hidden",
          px: 2.25,
          pt: 1.75,
          pb: 1,
          borderRadius: 2,
        }}
      >
        <Stack
          direction="row"
          sx={{
            flexShrink: 0,
            alignItems: "center",
            justifyContent: "space-between",
            mb: 0.75,
            gap: 1,
          }}
        >
          <Typography component="h2" variant="h2" sx={{ fontSize: 13.5 }}>
            {t("用量分布")}
          </Typography>
          <Box
            role="group"
            aria-label={t("用量分布维度")}
            sx={{ display: "inline-flex", gap: 0.5 }}
          >
            {(
              [
                ["model", t("按模型")],
                ["provider", t("按渠道")],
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
                    minHeight: 24,
                    minWidth: 0,
                    px: 1,
                    py: 0.25,
                    fontSize: 12,
                    fontWeight: active ? 600 : 400,
                    color: active ? "text.primary" : "text.secondary",
                    bgcolor: active ? "action.selected" : "transparent",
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
                    {breakdownView === "model" ? t("模型") : t("渠道")}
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
                    {t("请求")}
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
                      pr: 0,
                      bgcolor: "background.paper",
                    }}
                  >
                    {t("花费")}
                  </TableCell>
                </TableRow>
              </TableHead>
              <TableBody>
                {breakdownRows.map((row) => {
                  const tokens = totalUsageTokens(row.usage);
                  const pricedRequests = Math.max(
                    0,
                    row.requestCount - row.unpricedRequests,
                  );
                  const allUnpriced =
                    pricedRequests === 0 && row.unpricedRequests > 0;
                  return (
                    <TableRow
                      key={row.key}
                      hover
                      sx={{ "&:last-child td": { borderBottom: 0 } }}
                    >
                      <TableCell
                        sx={{ py: 1, pl: 0, fontSize: 13, fontWeight: 500 }}
                      >
                        {row.label}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{ py: 1, fontSize: 12.5, color: "text.secondary" }}
                      >
                        {formatCompactInteger(row.requestCount)}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{ py: 1, fontSize: 12.5, color: "text.secondary" }}
                      >
                        {formatCompactInteger(tokens)}
                      </TableCell>
                      <TableCell
                        align="right"
                        sx={{
                          py: 1,
                          pr: 0,
                          fontSize: 13,
                          fontWeight: 500,
                          color: allUnpriced
                            ? "text.secondary"
                            : "text.primary",
                        }}
                      >
                        {formatUsdClean(
                          row.costUsd,
                          pricedRequests,
                          row.unpricedRequests,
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

      {receiptOpen ? (
        <ReceiptDialog
          settings={props.data.settings}
          onClose={() => setReceiptOpen(false)}
        />
      ) : null}
    </Box>
  );
}
