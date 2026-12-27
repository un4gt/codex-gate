/**
 * THROWAWAY PROTOTYPE PRIMITIVES — DEV ONLY.
 * Breathable Pharos × llmio instrument primitives in direct MUI components:
 * - Spacious 8px hairline panels with generous padding (22px × 20px) & zero subtitle clutter
 * - StatusMark (13.5px outlined icon + text, never noisy colored chips)
 * - SegmentedGroup (30px outer 6px frame + 2px inset -> 4px concentric thumb)
 * - Feather-light single-axis @mui/x-charts (sparse 4-tick X-axis, 1.6px curve, 8% translucent wash)
 * - Unhurried 5-column sub-pages with 50px single-line rows matching llmio's generous whitespace
 */
import CheckCircleOutlineOutlined from "@mui/icons-material/CheckCircleOutlineOutlined";
import ContentCopyOutlined from "@mui/icons-material/ContentCopyOutlined";
import DeleteOutlineOutlined from "@mui/icons-material/DeleteOutlineOutlined";
import EditOutlined from "@mui/icons-material/EditOutlined";
import ErrorOutlineOutlined from "@mui/icons-material/ErrorOutlineOutlined";
import OpenInNewOutlined from "@mui/icons-material/OpenInNewOutlined";
import PlayArrowOutlined from "@mui/icons-material/PlayArrowOutlined";
import RadioButtonCheckedOutlined from "@mui/icons-material/RadioButtonCheckedOutlined";
import SearchOutlined from "@mui/icons-material/SearchOutlined";
import TerminalOutlined from "@mui/icons-material/TerminalOutlined";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import IconButton from "@mui/material/IconButton";
import InputAdornment from "@mui/material/InputAdornment";
import MenuItem from "@mui/material/MenuItem";
import Stack from "@mui/material/Stack";
import Switch from "@mui/material/Switch";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import { BarChart } from "@mui/x-charts/BarChart";
import { LineChart, lineClasses } from "@mui/x-charts/LineChart";
import { useState, type ReactNode } from "react";

import type {
  PharosBucket,
  PharosKeyRow,
  PharosLogSample,
  PharosPalette,
  PharosRouteRow,
  PharosUpstreamRow,
} from "./pharosData";

export const readingSx = {
  fontFamily: 'ui-monospace, "Cascadia Code", Consolas, monospace',
  fontVariantNumeric: "tabular-nums",
} as const;

export function PharosPanel(props: {
  title?: string;
  note?: string;
  action?: ReactNode;
  pal: PharosPalette;
  noBodyPad?: boolean;
  children: ReactNode;
}) {
  const { pal } = props;
  return (
    <Box
      sx={{
        minWidth: 0,
        bgcolor: pal.surface,
        border: `1px solid ${pal.border}`,
        borderRadius: "8px",
        display: "flex",
        flexDirection: "column",
      }}
    >
      {props.title ? (
        <Stack
          direction="row"
          sx={{
            px: 2.75,
            pt: 2.25,
            pb: props.noBodyPad ? 1.75 : 1.5,
            alignItems: props.note ? "flex-start" : "center",
            justifyContent: "space-between",
            gap: 1.5,
          }}
        >
          <Box sx={{ minWidth: 0 }}>
            <Typography
              component="h3"
              sx={{
                fontSize: "0.875rem",
                fontWeight: 600,
                lineHeight: 1.35,
                color: pal.ink,
              }}
            >
              {props.title}
            </Typography>
            {props.note ? (
              <Typography
                sx={{
                  fontSize: "0.75rem",
                  lineHeight: 1.4,
                  color: pal.muted,
                  mt: 0.35,
                }}
              >
                {props.note}
              </Typography>
            ) : null}
          </Box>
          {props.action ? <Box sx={{ flexShrink: 0 }}>{props.action}</Box> : null}
        </Stack>
      ) : null}
      <Box
        sx={{
          px: props.noBodyPad ? 0 : 2.75,
          pb: props.noBodyPad ? 0 : 2.5,
          pt: props.title ? 0 : 2.5,
          minWidth: 0,
        }}
      >
        {props.children}
      </Box>
    </Box>
  );
}

/** Icon + Text + High-Contrast Status Ink (never loud colored pills) */
export function StatusMark(props: {
  status: "good" | "warning" | "error";
  label: string;
  pal: PharosPalette;
}) {
  const { pal, status } = props;
  const color =
    status === "good"
      ? pal.goodInk
      : status === "warning"
        ? pal.warnInk
        : pal.critInk;
  const Icon =
    status === "good"
      ? CheckCircleOutlineOutlined
      : status === "warning"
        ? RadioButtonCheckedOutlined
        : ErrorOutlineOutlined;

  return (
    <Box
      component="span"
      sx={{
        display: "inline-flex",
        alignItems: "center",
        gap: 0.6,
        whiteSpace: "nowrap",
      }}
    >
      <Icon sx={{ fontSize: 14, color, flexShrink: 0 }} />
      <Box component="span" sx={{ fontSize: "0.78rem", color, fontWeight: 500 }}>
        {props.label}
      </Box>
    </Box>
  );
}

/** Concentric 30px segmented radio control (`6px` outer - `2px` pad = `4px` inner) */
export function SegmentedGroup<T extends string>(props: {
  options: ReadonlyArray<{ value: T; label: string }>;
  value: T;
  onChange: (next: T) => void;
  pal: PharosPalette;
  solidActive?: boolean;
}) {
  const { pal } = props;
  return (
    <Box
      role="radiogroup"
      sx={{
        display: "inline-flex",
        alignItems: "center",
        gap: "2px",
        p: "2px",
        borderRadius: "6px",
        border: `1px solid ${pal.border}`,
        bgcolor: pal.surface,
      }}
    >
      {props.options.map((opt) => {
        const active = opt.value === props.value;
        return (
          <Button
            key={opt.value}
            type="button"
            role="radio"
            aria-checked={active}
            size="small"
            variant="text"
            onClick={() => props.onChange(opt.value)}
            sx={{
              minWidth: 0,
              minHeight: 24,
              height: 24,
              px: 1.35,
              py: 0,
              borderRadius: "4px",
              fontSize: "0.75rem",
              lineHeight: 1.2,
              fontWeight: active ? 600 : 400,
              bgcolor: active
                ? props.solidActive
                  ? pal.primary
                  : pal.subtle
                : "transparent",
              color: active
                ? props.solidActive
                  ? pal.primaryFg
                  : pal.ink
                : pal.muted,
              "&:hover": {
                bgcolor: active
                  ? props.solidActive
                    ? pal.primary
                    : pal.subtle
                  : pal.hover,
                color: active && props.solidActive ? pal.primaryFg : pal.ink,
              },
            }}
          >
            {opt.label}
          </Button>
        );
      })}
    </Box>
  );
}

/** Quiet inline dot legend placed in panel header action slot */
export function ChartLegendInline(props: {
  items: ReadonlyArray<{ label: string; color: string }>;
  pal: PharosPalette;
}) {
  return (
    <Stack direction="row" spacing={1.75} sx={{ alignItems: "center" }}>
      {props.items.map((it) => (
        <Stack key={it.label} direction="row" spacing={0.6} sx={{ alignItems: "center" }}>
          <Box
            sx={{
              width: 7,
              height: 7,
              borderRadius: "2px",
              bgcolor: it.color,
              flexShrink: 0,
            }}
          />
          <Typography sx={{ fontSize: "0.72rem", color: props.pal.muted, lineHeight: 1.2 }}>
            {it.label}
          </Typography>
        </Stack>
      ))}
    </Stack>
  );
}

const commonChartSx = (pal: PharosPalette) => ({
  "& .MuiChartsAxis-tickLabel": {
    fill: `${pal.muted} !important`,
    fontSize: "11px !important",
    fontFamily: 'ui-monospace, "Cascadia Code", Consolas, monospace',
  },
  "& .MuiChartsGrid-line": {
    stroke: `${pal.border} !important`,
    strokeWidth: 1,
  },
  [`& .${lineClasses.area}`]: {
    fillOpacity: 0.08,
    filter: "none",
  },
  [`& .${lineClasses.line}`]: {
    strokeWidth: 1.65,
  },
});

export function PharosRequestChart(props: {
  buckets: PharosBucket[];
  mult: number;
  pal: PharosPalette;
  height?: number;
}) {
  const { pal, buckets, mult } = props;
  const h = props.height ?? 210;
  return (
    <BarChart
      skipAnimation
      hideLegend
      height={h}
      margin={{ top: 10, right: 10, bottom: 4, left: 2 }}
      grid={{ horizontal: true }}
      xAxis={[
        {
          scaleType: "band",
          data: buckets.map((b) => b.time),
          categoryGapRatio: 0.66,
          tickInterval: (_v, idx) => idx % 3 === 0,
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
        },
      ]}
      series={[
        {
          data: buckets.map((b) => Math.round(b.success * mult)),
          label: "成功",
          stack: "req",
          color: pal.s6Green,
        },
        {
          data: buckets.map((b) => Math.round(b.failed * mult)),
          label: "失败",
          stack: "req",
          color: pal.s8Red,
        },
      ]}
      borderRadius={2}
      sx={commonChartSx(pal)}
    />
  );
}

export function PharosTokenChart(props: {
  buckets: PharosBucket[];
  mult: number;
  pal: PharosPalette;
  height?: number;
}) {
  const { pal, buckets, mult } = props;
  const h = props.height ?? 210;
  return (
    <LineChart
      skipAnimation
      hideLegend
      height={h}
      margin={{ top: 10, right: 20, bottom: 4, left: 2 }}
      grid={{ horizontal: true }}
      xAxis={[
        {
          scaleType: "point",
          data: buckets.map((b) => b.time),
          tickInterval: (_v, idx) => idx % 3 === 0,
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
          valueFormatter: (v: number) =>
            v === 0
              ? "0"
              : v >= 1000
                ? `${Number((v / 1000).toFixed(1))}M`
                : `${Math.round(v)}K`,
        },
      ]}
      series={[
        {
          data: buckets.map((b) => Math.round(b.freshInput * mult)),
          label: "输入",
          stack: "tok",
          area: true,
          showMark: false,
          curve: "monotoneX",
          color: pal.s1Blue,
        },
        {
          data: buckets.map((b) => Math.round(b.cachedRead * mult)),
          label: "缓存",
          stack: "tok",
          area: true,
          showMark: false,
          curve: "monotoneX",
          color: pal.s3Teal,
        },
        {
          data: buckets.map((b) => Math.round(b.output * mult)),
          label: "输出",
          stack: "tok",
          area: true,
          showMark: false,
          curve: "monotoneX",
          color: pal.s2Copper,
        },
      ]}
      sx={commonChartSx(pal)}
    />
  );
}

export function PharosCostChart(props: {
  buckets: PharosBucket[];
  mult: number;
  pal: PharosPalette;
  height?: number;
}) {
  const { pal, buckets, mult } = props;
  const h = props.height ?? 210;
  return (
    <LineChart
      skipAnimation
      hideLegend
      height={h}
      margin={{ top: 10, right: 20, bottom: 4, left: 2 }}
      grid={{ horizontal: true }}
      xAxis={[
        {
          scaleType: "point",
          data: buckets.map((b) => b.time),
          tickInterval: (_v, idx) => idx % 3 === 0,
          disableLine: true,
          disableTicks: true,
        },
      ]}
      yAxis={[
        {
          width: 38,
          tickNumber: 4,
          disableLine: true,
          disableTicks: true,
          valueFormatter: (v: number) => (v === 0 ? "$0" : `$${v.toFixed(1)}`),
        },
      ]}
      series={[
        {
          data: buckets.map((b) => Number((b.costUsd * mult).toFixed(3))),
          label: "成本 (USD)",
          area: true,
          showMark: false,
          curve: "monotoneX",
          color: pal.primary,
        },
      ]}
      sx={commonChartSx(pal)}
    />
  );
}

/** Clean square 28px icon action button (exact llmio table row aesthetic) */
function SquareIconAction(props: {
  title: string;
  onClick?: () => void;
  danger?: boolean;
  pal: PharosPalette;
  children: ReactNode;
}) {
  const { pal } = props;
  return (
    <Tooltip title={props.title}>
      <IconButton
        size="small"
        aria-label={props.title}
        onClick={props.onClick}
        sx={{
          width: 28,
          height: 28,
          borderRadius: "6px",
          border: `1px solid ${props.danger ? "transparent" : pal.border}`,
          bgcolor: props.danger ? pal.s8Red : pal.surface,
          color: props.danger ? "#ffffff" : pal.ink,
          "& .MuiSvgIcon-root": { fontSize: 14.5 },
          "&:hover": {
            bgcolor: props.danger ? pal.critInk : pal.subtle,
          },
        }}
      >
        {props.children}
      </IconButton>
    </Tooltip>
  );
}

/** Sub-page: Upstreams / Providers (spacious 5-column llmio-caliber table) */
export function PharosUpstreamsView(props: {
  upstreams: PharosUpstreamRow[];
  probingId: number | null;
  onProbe: (id: number) => void;
  pal: PharosPalette;
}) {
  const { pal } = props;
  const [search, setSearch] = useState("");
  const [proto, setProto] = useState("all");

  const filtered = props.upstreams.filter((u) => {
    if (proto !== "all" && u.protocolLabel !== proto) return false;
    if (search.trim() && !u.name.toLowerCase().includes(search.trim().toLowerCase())) {
      return false;
    }
    return true;
  });

  return (
    <Stack spacing={2.5}>
      <Stack direction="row" spacing={2} sx={{ alignItems: "flex-end", flexWrap: "wrap" }}>
        <Box sx={{ width: 260 }}>
          <Typography sx={{ fontSize: "0.75rem", color: pal.muted, mb: 0.6 }}>
            渠道名称
          </Typography>
          <TextField
            size="small"
            fullWidth
            placeholder="输入名称"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            slotProps={{
              input: {
                startAdornment: (
                  <InputAdornment position="start">
                    <SearchOutlined sx={{ fontSize: 16, color: pal.muted }} />
                  </InputAdornment>
                ),
                sx: { height: 34, fontSize: "0.8125rem", borderRadius: "6px", bgcolor: pal.surface },
              },
            }}
          />
        </Box>
        <Box sx={{ width: 180 }}>
          <Typography sx={{ fontSize: "0.75rem", color: pal.muted, mb: 0.6 }}>
            协议类型
          </Typography>
          <TextField
            select
            fullWidth
            size="small"
            value={proto}
            onChange={(e) => setProto(e.target.value)}
            slotProps={{
              input: {
                sx: { height: 34, fontSize: "0.8125rem", borderRadius: "6px", bgcolor: pal.surface },
              },
            }}
          >
            <MenuItem value="all" sx={{ fontSize: "0.8125rem" }}>全部</MenuItem>
            <MenuItem value="codex-oauth" sx={{ fontSize: "0.8125rem" }}>codex-oauth</MenuItem>
            <MenuItem value="anthropic" sx={{ fontSize: "0.8125rem" }}>anthropic</MenuItem>
            <MenuItem value="gemini" sx={{ fontSize: "0.8125rem" }}>gemini</MenuItem>
            <MenuItem value="openai" sx={{ fontSize: "0.8125rem" }}>openai</MenuItem>
          </TextField>
        </Box>
        <Box sx={{ ml: "auto" }}>
          <Button
            type="button"
            size="small"
            variant="contained"
            sx={{
              minHeight: 34,
              px: 2,
              borderRadius: "6px",
              fontSize: "0.8125rem",
              bgcolor: pal.primary,
              color: pal.primaryFg,
              "&:hover": { bgcolor: pal.primary, opacity: 0.92 },
            }}
          >
            添加渠道
          </Button>
        </Box>
      </Stack>

      <PharosPanel
        pal={pal}
        title="渠道列表"
        note={`共 ${filtered.length} 个`}
        noBodyPad
      >
        <TableContainer>
          <Table size="small">
            <TableHead>
              <TableRow sx={{ bgcolor: pal.subtle }}>
                {["名称", "协议", "出站代理", "状态", "操作"].map((h, i) => (
                  <TableCell
                    key={h}
                    align={i === 4 ? "right" : "left"}
                    sx={{
                      py: 1.35,
                      px: 2.75,
                      fontSize: "0.75rem",
                      fontWeight: 600,
                      color: pal.muted,
                      bgcolor: pal.subtle,
                      borderColor: pal.border,
                    }}
                  >
                    {h}
                  </TableCell>
                ))}
              </TableRow>
            </TableHead>
            <TableBody>
              {filtered.map((row) => (
                <TableRow key={row.id} sx={{ "&:hover": { bgcolor: pal.subtle } }}>
                  <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.84rem", fontWeight: 600, color: pal.ink, borderColor: pal.border }}>
                    {row.name}
                  </TableCell>
                  <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border, ...readingSx }}>
                    {row.protocolLabel}
                  </TableCell>
                  <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border, ...readingSx }}>
                    {row.proxy}
                  </TableCell>
                  <TableCell sx={{ py: 1.65, px: 2.75, borderColor: pal.border }}>
                    <StatusMark
                      pal={pal}
                      status={row.status}
                      label={props.probingId === row.id ? "测活中…" : `${row.latencyMs}ms`}
                    />
                  </TableCell>
                  <TableCell align="right" sx={{ py: 1.65, px: 2.75, borderColor: pal.border }}>
                    <Stack direction="row" spacing={0.85} sx={{ justifyContent: "flex-end" }}>
                      <SquareIconAction
                        pal={pal}
                        title="测活"
                        onClick={() => props.onProbe(row.id)}
                      >
                        <PlayArrowOutlined />
                      </SquareIconAction>
                      <SquareIconAction pal={pal} title="编辑">
                        <EditOutlined />
                      </SquareIconAction>
                      <SquareIconAction pal={pal} title="控制台">
                        <OpenInNewOutlined />
                      </SquareIconAction>
                      <SquareIconAction pal={pal} title="删除" danger>
                        <DeleteOutlineOutlined />
                      </SquareIconAction>
                    </Stack>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </TableContainer>
      </PharosPanel>
    </Stack>
  );
}

/** Sub-page: Model Routing & Seamless Switching (3 calm columns) */
export function PharosRoutesView(props: {
  routes: PharosRouteRow[];
  onPromote: (routeId: string, idx: number) => void;
  onToggleFallback: (routeId: string) => void;
  pal: PharosPalette;
}) {
  const { pal } = props;
  return (
    <PharosPanel
      pal={pal}
      title="模型路由"
      note="点击备选模型即可切为主用"
      noBodyPad
    >
      <TableContainer>
        <Table size="small">
          <TableHead>
            <TableRow sx={{ bgcolor: pal.subtle }}>
              {["请求别名", "主备模型链", "自动回退"].map((h, i) => (
                <TableCell
                  key={h}
                  align={i === 2 ? "right" : "left"}
                  sx={{
                    py: 1.35,
                    px: 2.75,
                    fontSize: "0.75rem",
                    fontWeight: 600,
                    color: pal.muted,
                    bgcolor: pal.subtle,
                    borderColor: pal.border,
                  }}
                >
                  {h}
                </TableCell>
              ))}
            </TableRow>
          </TableHead>
          <TableBody>
            {props.routes.map((r) => (
              <TableRow key={r.id} sx={{ "&:hover": { bgcolor: pal.subtle } }}>
                <TableCell sx={{ py: 1.75, px: 2.75, fontSize: "0.84rem", fontWeight: 600, color: pal.ink, borderColor: pal.border, ...readingSx }}>
                  {r.model}
                </TableCell>
                <TableCell sx={{ py: 1.75, px: 2.75, borderColor: pal.border }}>
                  <Stack direction="row" spacing={1} sx={{ alignItems: "center", flexWrap: "wrap" }}>
                    {r.targets.map((t, idx) => {
                      const primary = idx === 0;
                      return (
                        <Button
                          key={`${r.id}-${t.upstreamModel}`}
                          type="button"
                          size="small"
                          variant="text"
                          onClick={() => props.onPromote(r.id, idx)}
                          sx={{
                            minHeight: 28,
                            px: 1.35,
                            py: 0,
                            borderRadius: "6px",
                            fontSize: "0.78rem",
                            ...readingSx,
                            border: `1px solid ${primary ? pal.primary : pal.border}`,
                            bgcolor: primary ? pal.primarySoft : pal.surface,
                            color: primary ? pal.primary : pal.muted,
                            fontWeight: primary ? 600 : 400,
                          }}
                        >
                          {t.upstreamModel}
                        </Button>
                      );
                    })}
                  </Stack>
                </TableCell>
                <TableCell align="right" sx={{ py: 1.75, px: 2.75, borderColor: pal.border }}>
                  <Switch
                    size="small"
                    checked={r.fallback}
                    onChange={() => props.onToggleFallback(r.id)}
                  />
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableContainer>
    </PharosPanel>
  );
}

/** Sub-page: Access Keys + Windowed Limits + CLI Quick Connect (5 calm columns) */
export function PharosKeysView(props: {
  keys: PharosKeyRow[];
  pal: PharosPalette;
}) {
  const { pal } = props;
  const [copied, setCopied] = useState(false);
  return (
    <Stack spacing={2.5}>
      <PharosPanel
        pal={pal}
        title="Faro CLI 快速接入"
        action={
          <Button
            type="button"
            size="small"
            variant="outlined"
            onClick={() => {
              setCopied(true);
              void navigator.clipboard?.writeText("faro login && faro claude");
              window.setTimeout(() => setCopied(false), 1500);
            }}
            sx={{
              minHeight: 28,
              px: 1.35,
              borderRadius: "6px",
              borderColor: pal.border,
              color: pal.ink,
              fontSize: "0.75rem",
            }}
          >
            <ContentCopyOutlined sx={{ fontSize: 13.5, mr: 0.5 }} />
            {copied ? "已复制" : "复制"}
          </Button>
        }
      >
        <Stack direction="row" spacing={1.5} sx={{ alignItems: "center", fontSize: "0.8125rem", color: pal.ink, ...readingSx }}>
          <TerminalOutlined sx={{ fontSize: 16, color: pal.primary }} />
          <Box component="code">faro login &amp;&amp; faro claude</Box>
        </Stack>
      </PharosPanel>

      <PharosPanel
        pal={pal}
        title="访问密钥"
        note={`共 ${props.keys.length} 个`}
        noBodyPad
      >
        <TableContainer>
          <Table size="small">
            <TableHead>
              <TableRow sx={{ bgcolor: pal.subtle }}>
                {["名称", "5 小时额度", "今日额度", "RPM 上限", "最后活跃"].map((h, i) => (
                  <TableCell
                    key={h}
                    align={i === 4 ? "right" : "left"}
                    sx={{
                      py: 1.35,
                      px: 2.75,
                      fontSize: "0.75rem",
                      fontWeight: 600,
                      color: pal.muted,
                      bgcolor: pal.subtle,
                      borderColor: pal.border,
                    }}
                  >
                    {h}
                  </TableCell>
                ))}
              </TableRow>
            </TableHead>
            <TableBody>
              {props.keys.map((k) => {
                const near = k.limit5h != null && k.spend5h / k.limit5h > 0.8;
                return (
                  <TableRow key={k.id} sx={{ "&:hover": { bgcolor: pal.subtle } }}>
                    <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.84rem", fontWeight: 600, color: pal.ink, borderColor: pal.border }}>
                      {k.name}
                    </TableCell>
                    <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: near ? pal.warnInk : pal.ink, fontWeight: near ? 600 : 400, borderColor: pal.border, ...readingSx }}>
                      ${k.spend5h.toFixed(2)} / {k.limit5h ? `$${k.limit5h}` : "∞"}
                    </TableCell>
                    <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.ink, borderColor: pal.border, ...readingSx }}>
                      ${k.spendDay.toFixed(2)} / {k.limitDay ? `$${k.limitDay}` : "∞"}
                    </TableCell>
                    <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border, ...readingSx }}>
                      {k.rpm}
                    </TableCell>
                    <TableCell align="right" sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border, ...readingSx }}>
                      {k.lastUsed}
                    </TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        </TableContainer>
      </PharosPanel>
    </Stack>
  );
}

/** Sub-page: Request Logs (6 clean single-line columns) */
export function PharosLogsView(props: {
  logs: PharosLogSample[];
  pal: PharosPalette;
}) {
  const { pal } = props;
  return (
    <PharosPanel
      pal={pal}
      title="请求日志"
      action={
        <Button
          type="button"
          size="small"
          variant="outlined"
          sx={{ minHeight: 28, px: 1.35, borderRadius: "6px", fontSize: "0.75rem", borderColor: pal.border, color: pal.ink }}
        >
          导出 CSV
        </Button>
      }
      noBodyPad
    >
      <TableContainer>
        <Table size="small">
          <TableHead>
            <TableRow sx={{ bgcolor: pal.subtle }}>
              {["时间", "状态", "模型", "渠道", "首包耗时", "成本"].map((h, idx) => (
                <TableCell
                  key={h}
                  align={idx >= 4 ? "right" : "left"}
                  sx={{
                    py: 1.35,
                    px: 2.75,
                    fontSize: "0.75rem",
                    fontWeight: 600,
                    color: pal.muted,
                    bgcolor: pal.subtle,
                    borderColor: pal.border,
                  }}
                >
                  {h}
                </TableCell>
              ))}
            </TableRow>
          </TableHead>
          <TableBody>
            {props.logs.map((row) => (
              <TableRow key={row.id} sx={{ "&:hover": { bgcolor: pal.subtle } }}>
                <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border, ...readingSx }}>
                  {row.time}
                </TableCell>
                <TableCell sx={{ py: 1.65, px: 2.75, borderColor: pal.border }}>
                  <StatusMark pal={pal} status={row.status} label={String(row.httpCode)} />
                </TableCell>
                <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.84rem", fontWeight: 600, color: pal.ink, borderColor: pal.border }}>
                  {row.upstreamModel}
                </TableCell>
                <TableCell sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.muted, borderColor: pal.border }}>
                  {row.provider}
                </TableCell>
                <TableCell align="right" sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", color: pal.ink, borderColor: pal.border, ...readingSx }}>
                  {row.ttftSec.toFixed(2)}s
                </TableCell>
                <TableCell align="right" sx={{ py: 1.65, px: 2.75, fontSize: "0.8125rem", fontWeight: 600, color: pal.ink, borderColor: pal.border, ...readingSx }}>
                  ${row.costUsd.toFixed(4)}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableContainer>
    </PharosPanel>
  );
}
