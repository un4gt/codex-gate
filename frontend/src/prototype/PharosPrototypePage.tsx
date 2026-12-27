/**
 * THROWAWAY UI PROTOTYPE — PHAROS × LLMIO BREATHABLE EDITION (DIRECTION A LINEAGE).
 * Question: "Within Direction A's Pharos Bronze × llmio aesthetic, how much whitespace
 * and component restraint feels calm and effortless ('小巧、克制、精美、有呼吸感') with zero scrollbars?"
 *
 * Switchable via `?variant=A|B|C` and `←` / `→` keyboard shortcuts (dev-only):
 * - A (极简留白): 5 pure 2-line KPI cards + 2 wide airy trend panels (maximum breathing room).
 * - B (灯塔原韵): llmio-style wide breathing In-Flight Beacon card + 6 pure 2-line KPIs + 2 wide trend panels.
 * - C (轻控留白): 4 spacious 2-line KPIs + 2 wide trend panels + 2 ultra-clean single-line quick cards.
 */
import ChevronLeftOutlined from "@mui/icons-material/ChevronLeftOutlined";
import ChevronRightOutlined from "@mui/icons-material/ChevronRightOutlined";
import DarkModeOutlined from "@mui/icons-material/DarkModeOutlined";
import DnsOutlined from "@mui/icons-material/DnsOutlined";
import FilterListOutlined from "@mui/icons-material/FilterListOutlined";
import InsightsOutlined from "@mui/icons-material/InsightsOutlined";
import KeyOutlined from "@mui/icons-material/KeyOutlined";
import LightModeOutlined from "@mui/icons-material/LightModeOutlined";
import RefreshOutlined from "@mui/icons-material/RefreshOutlined";
import SettingsOutlined from "@mui/icons-material/SettingsOutlined";
import ViewInArOutlined from "@mui/icons-material/ViewInArOutlined";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import IconButton from "@mui/material/IconButton";
import Stack from "@mui/material/Stack";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import useMediaQuery from "@mui/material/useMediaQuery";
import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router";

import { FaroLogo } from "@/components/console/FaroLogo";
import {
  getPharosPalette,
  INITIAL_KEYS,
  INITIAL_LOGS,
  INITIAL_ROUTES,
  INITIAL_UPSTREAMS,
  PHAROS_BUCKETS,
  type PharosNavKey,
  type PharosPeriod,
  type PharosRouteRow,
  type PharosUpstreamRow,
} from "./pharosData";
import {
  ChartLegendInline,
  PharosCostChart,
  PharosKeysView,
  PharosLogsView,
  PharosPanel,
  PharosRequestChart,
  PharosRoutesView,
  PharosTokenChart,
  PharosUpstreamsView,
  readingSx,
  SegmentedGroup,
  StatusMark,
} from "./PharosPrimitives";

type VariantKey = "A" | "B" | "C";

const VARIANT_META: ReadonlyArray<{ key: VariantKey; name: string }> = [
  { key: "A", name: "A · 极简留白（5 格读数 + 双联宽幅趋势）" },
  { key: "B", name: "B · 灯塔原韵（宽幅在途灯塔卡 + 6 格纯读数 + 双联趋势）" },
  { key: "C", name: "C · 轻控留白（4 格读数 + 双联趋势 + 极简快捷双卡）" },
];

const NAV_OBSERVE: ReadonlyArray<{
  key: PharosNavKey;
  label: string;
  icon: typeof InsightsOutlined;
}> = [
  { key: "overview", label: "总览", icon: InsightsOutlined },
  { key: "logs", label: "请求日志", icon: FilterListOutlined },
];

const NAV_CONFIG: ReadonlyArray<{
  key: PharosNavKey;
  label: string;
  icon: typeof DnsOutlined;
}> = [
  { key: "upstreams", label: "上游渠道", icon: DnsOutlined },
  { key: "models", label: "模型路由", icon: ViewInArOutlined },
  { key: "keys", label: "访问密钥", icon: KeyOutlined },
  { key: "settings", label: "系统设置", icon: SettingsOutlined },
];

const PERIOD_OPTIONS: ReadonlyArray<{ value: PharosPeriod; label: string }> = [
  { value: "today", label: "今天" },
  { value: "24h", label: "近 24 小时" },
  { value: "7d", label: "近 7 天" },
  { value: "30d", label: "近 30 天" },
];

const METRIC_TAB_OPTIONS: ReadonlyArray<{ value: "tok" | "cost"; label: string }> = [
  { value: "tok", label: "Token" },
  { value: "cost", label: "成本" },
];

function periodScale(p: PharosPeriod): number {
  switch (p) {
    case "today":
      return 1;
    case "24h":
      return 1.35;
    case "7d":
      return 6.2;
    case "30d":
      return 24.5;
  }
}

function normalizeVariant(raw: string | null): VariantKey {
  const upper = (raw ?? "A").toUpperCase();
  if (upper === "B" || upper === "C") return upper;
  return "A";
}

function isEditable(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

export default function PharosPrototypePage() {
  const [searchParams, setSearchParams] = useSearchParams();
  const variant = normalizeVariant(searchParams.get("variant"));
  const shortViewport = useMediaQuery("(max-height: 810px)");

  const [colorMode, setColorMode] = useState<"light" | "dark">("light");
  const [nav, setNav] = useState<PharosNavKey>("overview");
  const [period, setPeriod] = useState<PharosPeriod>("24h");
  const [sidebarOpen, setSidebarOpen] = useState(true);
  const [rightMetric, setRightMetric] = useState<"tok" | "cost">("tok");
  const [upstreams, setUpstreams] = useState<PharosUpstreamRow[]>(INITIAL_UPSTREAMS);
  const [routes, setRoutes] = useState<PharosRouteRow[]>(INITIAL_ROUTES);
  const [probingId, setProbingId] = useState<number | null>(null);

  const pal = useMemo(() => getPharosPalette(variant, colorMode), [variant, colorMode]);
  const mult = periodScale(period);

  const selectVariant = (next: VariantKey) => {
    const updated = new URLSearchParams(searchParams);
    updated.set("variant", next);
    setSearchParams(updated, { replace: true });
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (isEditable(e.target) || e.metaKey || e.ctrlKey || e.altKey) return;
      const idx = VARIANT_META.findIndex((v) => v.key === variant);
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        selectVariant(VARIANT_META[(idx - 1 + VARIANT_META.length) % VARIANT_META.length].key);
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        selectVariant(VARIANT_META[(idx + 1) % VARIANT_META.length].key);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const handleProbe = (id: number) => {
    setProbingId(id);
    window.setTimeout(() => {
      const ms = 210 + Math.floor(Math.random() * 160);
      setUpstreams((cur) =>
        cur.map((u) => (u.id === id ? { ...u, status: "good", latencyMs: ms } : u)),
      );
      setProbingId(null);
    }, 340);
  };

  const handlePromote = (routeId: string, idx: number) => {
    if (idx <= 0) return;
    setRoutes((cur) =>
      cur.map((r) => {
        if (r.id !== routeId) return r;
        const copy = [...r.targets];
        const [picked] = copy.splice(idx, 1);
        copy.unshift(picked);
        return { ...r, targets: copy };
      }),
    );
  };

  const handleToggleFallback = (routeId: string) => {
    setRoutes((cur) =>
      cur.map((r) => (r.id === routeId ? { ...r, fallback: !r.fallback } : r)),
    );
  };

  // Aggregated readings
  const totalReq = Math.round(
    PHAROS_BUCKETS.reduce((s, b) => s + b.success + b.failed, 0) * mult,
  );
  const totalFail = Math.round(PHAROS_BUCKETS.reduce((s, b) => s + b.failed, 0) * mult);
  const okPct = (((totalReq - totalFail) / Math.max(1, totalReq)) * 100).toFixed(1);
  const totalTokK = Math.round(
    PHAROS_BUCKETS.reduce((s, b) => s + b.freshInput + b.cachedRead + b.output, 0) * mult,
  );
  const cachedK = Math.round(PHAROS_BUCKETS.reduce((s, b) => s + b.cachedRead, 0) * mult);
  const promptK = Math.round(
    PHAROS_BUCKETS.reduce((s, b) => s + b.freshInput + b.cachedRead, 0) * mult,
  );
  const cachePct = ((cachedK / Math.max(1, promptK)) * 100).toFixed(1);
  const totalCost = PHAROS_BUCKETS.reduce((s, b) => s + b.costUsd, 0) * mult;
  const tokLabel = totalTokK >= 1000 ? `${(totalTokK / 1000).toFixed(1)}M` : `${totalTokK}K`;
  const healthyCount = upstreams.filter((u) => u.status === "good").length;

  const navTitle =
    nav === "overview"
      ? "系统概览"
      : [...NAV_OBSERVE, ...NAV_CONFIG].find((n) => n.key === nav)?.label ?? "系统概览";

  // Calm two-line metric card (NO forced 3rd-line filler prose!)
  const renderMetricCard = (
    item: { label: string; value: string; liveDot?: boolean; proportional?: boolean },
    compactPad = false,
  ) => (
    <Box
      key={item.label}
      sx={{
        px: compactPad ? 2.5 : 3,
        py: compactPad ? (shortViewport ? 1.85 : 2.25) : shortViewport ? 2.1 : 2.65,
        borderRadius: "8px",
        bgcolor: pal.surface,
        border: `1px solid ${pal.border}`,
        display: "flex",
        flexDirection: "column",
        justifyContent: "space-between",
        gap: compactPad ? 1 : 1.25,
      }}
    >
      <Stack direction="row" spacing={0.75} sx={{ alignItems: "center" }}>
        {item.liveDot ? (
          <Box
            sx={{
              width: 6,
              height: 6,
              borderRadius: "50%",
              bgcolor: pal.primary,
              flexShrink: 0,
            }}
          />
        ) : null}
        <Typography sx={{ fontSize: "0.78rem", color: pal.muted, lineHeight: 1.3 }}>
          {item.label}
        </Typography>
      </Stack>
      <Typography
        sx={{
          fontSize: compactPad ? "1.25rem" : "1.375rem",
          fontWeight: 600,
          lineHeight: 1.15,
          letterSpacing: "-0.02em",
          color: pal.ink,
          ...(item.proportional ? {} : readingSx),
        }}
      >
        {item.value}
      </Typography>
    </Box>
  );

  // Dual wide trend panels (zero subtitle sentences, quiet inline top-right controls)
  const renderDualTrendRow = (chartHeight: number) => (
    <Box
      sx={{
        display: "grid",
        gridTemplateColumns: { xs: "1fr", lg: "1fr 1fr" },
        gap: shortViewport ? "16px" : "20px",
      }}
    >
      <PharosPanel
        pal={pal}
        title="请求趋势"
        action={
          <ChartLegendInline
            pal={pal}
            items={[
              { label: "成功", color: pal.s6Green },
              { label: "失败", color: pal.s8Red },
            ]}
          />
        }
      >
        <PharosRequestChart
          buckets={PHAROS_BUCKETS}
          mult={mult}
          pal={pal}
          height={chartHeight}
        />
      </PharosPanel>

      <PharosPanel
        pal={pal}
        title={rightMetric === "tok" ? "Token 消耗趋势" : "成本趋势"}
        action={
          <Stack direction="row" spacing={1.75} sx={{ alignItems: "center" }}>
            {rightMetric === "tok" ? (
              <ChartLegendInline
                pal={pal}
                items={[
                  { label: "输入", color: pal.s1Blue },
                  { label: "缓存", color: pal.s3Teal },
                  { label: "输出", color: pal.s2Copper },
                ]}
              />
            ) : null}
            <SegmentedGroup
              pal={pal}
              options={METRIC_TAB_OPTIONS}
              value={rightMetric}
              onChange={setRightMetric}
            />
          </Stack>
        }
      >
        {rightMetric === "tok" ? (
          <PharosTokenChart
            buckets={PHAROS_BUCKETS}
            mult={mult}
            pal={pal}
            height={chartHeight}
          />
        ) : (
          <PharosCostChart
            buckets={PHAROS_BUCKETS}
            mult={mult}
            pal={pal}
            height={chartHeight}
          />
        )}
      </PharosPanel>
    </Box>
  );

  const renderOverviewContent = () => {
    if (variant === "A") {
      // A · 极简留白: 5 spacious 2-line KPIs + 2 wide airy charts
      const aCards = [
        { label: "在途请求", value: "2", liveDot: true, proportional: true },
        { label: "请求数", value: totalReq.toLocaleString() },
        { label: "成功率", value: `${okPct}%` },
        { label: "Token", value: tokLabel },
        { label: "折算成本", value: `$${totalCost.toFixed(2)}` },
      ];
      return (
        <Stack spacing={shortViewport ? 2.25 : 2.75}>
          <Box
            sx={{
              display: "grid",
              gridTemplateColumns: {
                xs: "repeat(2, 1fr)",
                md: "repeat(5, 1fr)",
              },
              gap: shortViewport ? "16px" : "20px",
            }}
          >
            {aCards.map((c) => renderMetricCard(c, false))}
          </Box>
          {renderDualTrendRow(shortViewport ? 225 : 265)}
        </Stack>
      );
    }

    if (variant === "B") {
      // B · 灯塔原韵: llmio-style wide calm In-Flight Beacon card + 6 pure 2-line KPIs + 2 wide charts
      const bCards = [
        { label: "请求数", value: totalReq.toLocaleString() },
        { label: "成功率", value: `${okPct}%` },
        { label: "Token", value: tokLabel },
        { label: "缓存命中率", value: `${cachePct}%` },
        { label: "首包 P50", value: "0.28s" },
        { label: "折算成本", value: `$${totalCost.toFixed(2)}` },
      ];
      return (
        <Stack spacing={shortViewport ? 1.85 : 2.25}>
          <Box
            sx={{
              px: 3.25,
              py: shortViewport ? 2 : 2.5,
              borderRadius: "8px",
              bgcolor: pal.surface,
              border: `1px solid ${pal.border}`,
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
            }}
          >
            <Box>
              <Stack direction="row" spacing={0.75} sx={{ alignItems: "center", mb: 0.75 }}>
                <Box
                  sx={{
                    width: 6,
                    height: 6,
                    borderRadius: "50%",
                    bgcolor: pal.primary,
                  }}
                />
                <Typography sx={{ fontSize: "0.78rem", color: pal.muted }}>
                  在途请求
                </Typography>
              </Stack>
              <Typography
                sx={{
                  fontSize: shortViewport ? "1.75rem" : "2rem",
                  fontWeight: 700,
                  lineHeight: 1.05,
                  letterSpacing: "-0.025em",
                  color: pal.ink,
                }}
              >
                2
              </Typography>
            </Box>
            <StatusMark
              pal={pal}
              status={healthyCount === upstreams.length ? "good" : "warning"}
              label={`${healthyCount}/${upstreams.length} 渠道正常`}
            />
          </Box>

          <Box
            sx={{
              display: "grid",
              gridTemplateColumns: {
                xs: "repeat(2, 1fr)",
                md: "repeat(3, 1fr)",
                lg: "repeat(6, 1fr)",
              },
              gap: shortViewport ? "14px" : "18px",
            }}
          >
            {bCards.map((c) => renderMetricCard(c, true))}
          </Box>

          {renderDualTrendRow(shortViewport ? 185 : 225)}
        </Stack>
      );
    }

    // C · 轻控留白: 4 spacious KPIs + 2 wide charts + 2 ultra-clean single-line quick cards
    const cCards = [
      { label: "请求数", value: totalReq.toLocaleString() },
      { label: "成功率", value: `${okPct}%` },
      { label: "Token", value: tokLabel },
      { label: "折算成本", value: `$${totalCost.toFixed(2)}` },
    ];
    return (
      <Stack spacing={shortViewport ? 1.85 : 2.25}>
        <Box
          sx={{
            display: "grid",
            gridTemplateColumns: { xs: "repeat(2, 1fr)", md: "repeat(4, 1fr)" },
            gap: shortViewport ? "16px" : "20px",
          }}
        >
          {cCards.map((c) => renderMetricCard(c, true))}
        </Box>

        {renderDualTrendRow(shortViewport ? 168 : 204)}

        <Box
          sx={{
            display: "grid",
            gridTemplateColumns: { xs: "1fr", lg: "1fr 1fr" },
            gap: shortViewport ? "16px" : "20px",
          }}
        >
          <PharosPanel
            pal={pal}
            title="主力模型"
            action={
              <Button
                type="button"
                size="small"
                variant="text"
                onClick={() => setNav("models")}
                sx={{
                  minHeight: 24,
                  px: 0.75,
                  fontSize: "0.75rem",
                  color: pal.muted,
                }}
              >
                全部
              </Button>
            }
          >
            <Stack spacing={shortViewport ? 1 : 1.25}>
              {routes.map((r) => (
                <Stack
                  key={r.id}
                  direction="row"
                  sx={{ alignItems: "center", justifyContent: "space-between", gap: 1.5 }}
                >
                  <Typography
                    sx={{
                      fontSize: "0.8125rem",
                      fontWeight: 500,
                      color: pal.ink,
                      ...readingSx,
                    }}
                  >
                    {r.model}
                  </Typography>
                  <Stack direction="row" spacing={0.75}>
                    {r.targets.slice(0, 2).map((t, idx) => {
                      const primary = idx === 0;
                      return (
                        <Button
                          key={`${r.id}-${t.upstreamModel}`}
                          type="button"
                          size="small"
                          variant="text"
                          onClick={() => handlePromote(r.id, idx)}
                          sx={{
                            minHeight: 25,
                            px: 1.1,
                            py: 0,
                            borderRadius: "5px",
                            fontSize: "0.75rem",
                            ...readingSx,
                            border: `1px solid ${primary ? pal.primary : pal.border}`,
                            bgcolor: primary ? pal.primarySoft : "transparent",
                            color: primary ? pal.primary : pal.muted,
                            fontWeight: primary ? 600 : 400,
                          }}
                        >
                          {t.upstreamModel}
                        </Button>
                      );
                    })}
                  </Stack>
                </Stack>
              ))}
            </Stack>
          </PharosPanel>

          <PharosPanel
            pal={pal}
            title="渠道状态"
            action={
              <Button
                type="button"
                size="small"
                variant="text"
                onClick={() => setNav("upstreams")}
                sx={{
                  minHeight: 24,
                  px: 0.75,
                  fontSize: "0.75rem",
                  color: pal.muted,
                }}
              >
                管理
              </Button>
            }
          >
            <Stack spacing={shortViewport ? 1 : 1.25}>
              {upstreams.map((u) => (
                <Stack
                  key={u.id}
                  direction="row"
                  sx={{ alignItems: "center", justifyContent: "space-between", gap: 1.5 }}
                >
                  <Typography sx={{ fontSize: "0.8125rem", fontWeight: 500, color: pal.ink }}>
                    {u.name}
                  </Typography>
                  <StatusMark
                    pal={pal}
                    status={u.status}
                    label={probingId === u.id ? "测活中…" : `${u.latencyMs}ms`}
                  />
                </Stack>
              ))}
            </Stack>
          </PharosPanel>
        </Box>
      </Stack>
    );
  };

  const renderSubView = () => {
    if (nav === "upstreams") {
      return (
        <PharosUpstreamsView
          upstreams={upstreams}
          probingId={probingId}
          onProbe={handleProbe}
          pal={pal}
        />
      );
    }
    if (nav === "models") {
      return (
        <PharosRoutesView
          routes={routes}
          onPromote={handlePromote}
          onToggleFallback={handleToggleFallback}
          pal={pal}
        />
      );
    }
    if (nav === "keys" || nav === "settings") {
      return <PharosKeysView keys={INITIAL_KEYS} pal={pal} />;
    }
    return <PharosLogsView logs={INITIAL_LOGS} pal={pal} />;
  };

  const renderNavButton = (item: {
    key: PharosNavKey;
    label: string;
    icon: typeof InsightsOutlined;
  }) => {
    const Icon = item.icon;
    const active = nav === item.key;
    const btn = (
      <Button
        key={item.key}
        type="button"
        size="small"
        variant="text"
        fullWidth
        onClick={() => setNav(item.key)}
        sx={{
          justifyContent: sidebarOpen ? "flex-start" : "center",
          minWidth: 0,
          minHeight: 36,
          px: sidebarOpen ? 1.5 : 0,
          mb: 0.5,
          borderRadius: "6px",
          gap: 1.25,
          fontSize: "0.825rem",
          fontWeight: active ? 600 : 400,
          bgcolor: active ? pal.primary : "transparent",
          color: active ? pal.primaryFg : pal.ink,
          "&:hover": {
            bgcolor: active ? pal.primary : pal.hover,
          },
        }}
      >
        <Icon
          sx={{
            fontSize: 17,
            color: active ? pal.primaryFg : pal.muted,
            flexShrink: 0,
          }}
        />
        {sidebarOpen ? <Box component="span">{item.label}</Box> : null}
      </Button>
    );
    return sidebarOpen ? (
      btn
    ) : (
      <Tooltip key={item.key} title={item.label} placement="right">
        {btn}
      </Tooltip>
    );
  };

  const currentMeta = VARIANT_META.find((v) => v.key === variant) ?? VARIANT_META[0];

  return (
    <Box
      sx={{
        height: "100dvh",
        overflow: "hidden",
        display: "flex",
        flexDirection: "column",
        bgcolor: pal.bg,
        color: pal.ink,
      }}
    >
      {/* Quiet 46px Pharos Top Bar */}
      <Box
        component="header"
        sx={{
          height: 46,
          flexShrink: 0,
          px: 2.5,
          bgcolor: pal.surface,
          borderBottom: `1px solid ${pal.border}`,
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
        }}
      >
        <Stack
          direction="row"
          spacing={1.1}
          onClick={() => setNav("overview")}
          sx={{ alignItems: "center", cursor: "pointer" }}
        >
          <FaroLogo size={20} />
          <Typography
            sx={{
              fontSize: "0.875rem",
              fontWeight: 700,
              letterSpacing: "0.03em",
              color: pal.primary,
            }}
          >
            FARO
          </Typography>
        </Stack>

        <Stack direction="row" spacing={1.5} sx={{ alignItems: "center" }}>
          <Typography
            sx={{
              fontSize: "0.75rem",
              color: pal.muted,
              ...readingSx,
            }}
          >
            v0.0.66
          </Typography>
          <Tooltip title={colorMode === "light" ? "切换暗色" : "切换亮色"}>
            <IconButton
              size="small"
              aria-label="切换明暗主题"
              onClick={() => setColorMode((m) => (m === "light" ? "dark" : "light"))}
              sx={{
                width: 30,
                height: 30,
                borderRadius: "6px",
                color: pal.muted,
                "&:hover": { bgcolor: pal.subtle, color: pal.ink },
              }}
            >
              {colorMode === "light" ? (
                <DarkModeOutlined sx={{ fontSize: 16 }} />
              ) : (
                <LightModeOutlined sx={{ fontSize: 16 }} />
              )}
            </IconButton>
          </Tooltip>
        </Stack>
      </Box>

      {/* Body: Collapsible Observe/Configure Sidebar + Breathable Main Canvas */}
      <Box sx={{ flex: 1, minHeight: 0, display: "flex" }}>
        <Box
          component="aside"
          sx={{
            width: sidebarOpen ? 196 : 56,
            flexShrink: 0,
            bgcolor: pal.sidebar,
            borderRight: `1px solid ${pal.border}`,
            display: "flex",
            flexDirection: "column",
            transition: "width 160ms ease",
          }}
        >
          <Box sx={{ flex: 1, px: 1.5, py: 2.25 }}>
            {sidebarOpen ? (
              <Typography
                sx={{
                  px: 1.25,
                  mb: 0.85,
                  fontSize: "0.72rem",
                  fontWeight: 500,
                  color: pal.muted,
                }}
              >
                观察
              </Typography>
            ) : null}
            {NAV_OBSERVE.map(renderNavButton)}

            <Box sx={{ height: 20 }} />

            {sidebarOpen ? (
              <Typography
                sx={{
                  px: 1.25,
                  mb: 0.85,
                  fontSize: "0.72rem",
                  fontWeight: 500,
                  color: pal.muted,
                }}
              >
                配置
              </Typography>
            ) : null}
            {NAV_CONFIG.map(renderNavButton)}
          </Box>

          <Box sx={{ p: 1.25, borderTop: `1px solid ${pal.border}` }}>
            <Button
              type="button"
              size="small"
              variant="text"
              fullWidth
              onClick={() => setSidebarOpen((v) => !v)}
              sx={{
                justifyContent: sidebarOpen ? "flex-start" : "center",
                minWidth: 0,
                minHeight: 32,
                px: sidebarOpen ? 1.25 : 0,
                borderRadius: "6px",
                gap: 1,
                fontSize: "0.78rem",
                color: pal.muted,
                "&:hover": { bgcolor: pal.hover, color: pal.ink },
              }}
            >
              {sidebarOpen ? (
                <>
                  <ChevronLeftOutlined sx={{ fontSize: 16 }} />
                  <Box component="span">收起菜单</Box>
                </>
              ) : (
                <ChevronRightOutlined sx={{ fontSize: 16 }} />
              )}
            </Button>
          </Box>
        </Box>

        {/* Breathable Main Canvas */}
        <Box
          component="main"
          sx={{
            flex: 1,
            minWidth: 0,
            minHeight: 0,
            overflowY: "auto",
            px: { xs: 3, lg: 4.5 },
            py: shortViewport ? 2.25 : 3.25,
          }}
        >
          <Box sx={{ maxWidth: 1320, mx: "auto" }}>
            <Stack
              direction="row"
              sx={{
                alignItems: "center",
                justifyContent: "space-between",
                mb: shortViewport ? 2.25 : 3,
                gap: 2,
                flexWrap: "wrap",
              }}
            >
              <Typography
                component="h1"
                sx={{
                  fontSize: "1.125rem",
                  fontWeight: 600,
                  letterSpacing: "-0.015em",
                  color: pal.ink,
                }}
              >
                {navTitle}
              </Typography>

              {nav === "overview" ? (
                <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
                  <SegmentedGroup
                    pal={pal}
                    options={PERIOD_OPTIONS}
                    value={period}
                    onChange={setPeriod}
                  />
                  <Tooltip title="刷新">
                    <IconButton
                      size="small"
                      aria-label="刷新概览"
                      onClick={() => setPeriod((p) => p)}
                      sx={{
                        width: 30,
                        height: 30,
                        borderRadius: "6px",
                        border: `1px solid ${pal.border}`,
                        bgcolor: pal.surface,
                        color: pal.muted,
                        "&:hover": { bgcolor: pal.subtle, color: pal.ink },
                      }}
                    >
                      <RefreshOutlined sx={{ fontSize: 15 }} />
                    </IconButton>
                  </Tooltip>
                </Stack>
              ) : null}
            </Stack>

            {nav === "overview" ? renderOverviewContent() : renderSubView()}
          </Box>
        </Box>
      </Box>

      {/* Quiet Floating Prototype Switcher (dev-only) */}
      <Box
        sx={{
          position: "fixed",
          bottom: 14,
          left: "50%",
          transform: "translateX(-50%)",
          zIndex: 1300,
          display: "inline-flex",
          alignItems: "center",
          gap: 0.75,
          px: 1.25,
          py: 0.5,
          borderRadius: "999px",
          bgcolor: colorMode === "light" ? "rgba(255,255,255,0.92)" : "rgba(28,31,38,0.94)",
          border: `1px solid ${pal.border}`,
          backdropFilter: "blur(8px)",
        }}
      >
        <IconButton
          size="small"
          aria-label="上一套密度方案"
          onClick={() => {
            const idx = VARIANT_META.findIndex((v) => v.key === variant);
            selectVariant(VARIANT_META[(idx - 1 + VARIANT_META.length) % VARIANT_META.length].key);
          }}
          sx={{ width: 22, height: 22, color: pal.muted }}
        >
          <ChevronLeftOutlined sx={{ fontSize: 15 }} />
        </IconButton>
        {VARIANT_META.map((v) => {
          const active = v.key === variant;
          return (
            <Button
              key={v.key}
              type="button"
              size="small"
              variant="text"
              onClick={() => selectVariant(v.key)}
              sx={{
                minWidth: 24,
                minHeight: 22,
                height: 22,
                px: 0.85,
                py: 0,
                borderRadius: "999px",
                fontSize: "0.72rem",
                fontWeight: 600,
                bgcolor: active ? pal.primary : "transparent",
                color: active ? pal.primaryFg : pal.muted,
                "&:hover": {
                  bgcolor: active ? pal.primary : pal.subtle,
                },
              }}
            >
              {v.key}
            </Button>
          );
        })}
        <Typography sx={{ fontSize: "0.72rem", color: pal.muted, px: 0.75, whiteSpace: "nowrap" }}>
          {currentMeta.name}
        </Typography>
        <IconButton
          size="small"
          aria-label="下一套密度方案"
          onClick={() => {
            const idx = VARIANT_META.findIndex((v) => v.key === variant);
            selectVariant(VARIANT_META[(idx + 1) % VARIANT_META.length].key);
          }}
          sx={{ width: 22, height: 22, color: pal.muted }}
        >
          <ChevronRightOutlined sx={{ fontSize: 15 }} />
        </IconButton>
      </Box>
    </Box>
  );
}
