import { usePageHeaderSlot } from "@/App";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import Accordion from "@mui/material/Accordion";
import AccordionDetails from "@mui/material/AccordionDetails";
import AccordionSummary from "@mui/material/AccordionSummary";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Checkbox from "@mui/material/Checkbox";
import Chip from "@mui/material/Chip";
import CircularProgress from "@mui/material/CircularProgress";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogContentText from "@mui/material/DialogContentText";
import DialogTitle from "@mui/material/DialogTitle";
import Divider from "@mui/material/Divider";
import Drawer from "@mui/material/Drawer";
import FormControlLabel from "@mui/material/FormControlLabel";
import IconButton from "@mui/material/IconButton";
import Menu from "@mui/material/Menu";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Stack from "@mui/material/Stack";
import Switch from "@mui/material/Switch";
import Tab from "@mui/material/Tab";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import Tabs from "@mui/material/Tabs";
import TextField from "@mui/material/TextField";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import { createPortal } from "react-dom";
import {
lazy,
Suspense,
useContext,
useEffect,
useRef,
useState,
type FormEvent,
} from "react";
import {
Link,
UNSAFE_DataRouterContext,
useBlocker,
useSearchParams,
type NavigateOptions,
} from "react-router";

import Plus from "@mui/icons-material/AddOutlined";
import ArrowDown from "@mui/icons-material/ArrowDownwardOutlined";
import ArrowUp from "@mui/icons-material/ArrowUpwardOutlined";
import BlockOutlined from "@mui/icons-material/BlockOutlined";
import ContentCopyOutlined from "@mui/icons-material/ContentCopyOutlined";
import DeleteOutlined from "@mui/icons-material/DeleteOutlined";
import ChevronDown from "@mui/icons-material/ExpandMoreOutlined";
import MoreHorizontal from "@mui/icons-material/MoreHorizOutlined";
import NetworkCheckOutlined from "@mui/icons-material/NetworkCheckOutlined";
import PlayArrowOutlined from "@mui/icons-material/PlayArrowOutlined";
import PlaylistAddOutlined from "@mui/icons-material/PlaylistAddOutlined";
import RefreshCw from "@mui/icons-material/RefreshOutlined";

import * as api from "@/lib/api";
import { formatCompactInteger, formatDateTime, formatMs } from "@/lib/format";
import { useI18n } from "@/lib/i18n";
import { parseBatchKeyInput } from "@/lib/keyBatchParser";
import {
createRequestOverridesDraft,
parseRequestOverridesDraft,
} from "@/lib/requestOverridesDraft";
import { routingAvailabilityLabel } from "@/lib/routingAvailability";
import type {
ConnectionSettings,
KeySelectionStrategy,
ProviderModel,
ProviderSummary,
ProviderWorkspace,
SystemConfigResponse,
UpstreamKeyMeta,
UpstreamKeyTestResult,
UpstreamModelTestResult,
UpstreamRuntimeState,
} from "@/lib/types";
import { CodexOAuthPanel } from "./CodexOAuthPanel";
import {
  commitUpstreamEntryDraft,
  createUpstreamEntryDraft,
  UpstreamEntryField,
} from "./UpstreamEntryField";
import { UpstreamKeyModels } from "./UpstreamKeyModels";
import {
  SyncUpstreamModelsDialog,
  UpstreamModelPicker,
} from "./UpstreamModelPicker";

const RulesEditor = lazy(() =>
  import("./console/RequestOverridesEditor").then((m) => ({
    default: m.RequestOverridesEditor,
  })),
);
const providerTypes = [
  ["openai", "OpenAI"],
  ["openai_compatible", "OpenAI Compatible"],
  ["openai_compatible_responses", "OpenAI Compatible (Responses)"],
  ["openai_codex_oauth", "OpenAI Codex OAuth"],
  ["anthropic", "Anthropic Messages"],
  ["gemini", "Google Gemini"],
];

interface ProviderPreset {
  id: string;
  label: string;
  name: string;
  provider_type: string;
  base_url: string;
}

const PROVIDER_PRESETS: ProviderPreset[] = [
  {
    id: "openai",
    label: "OpenAI 官方",
    name: "OpenAI",
    provider_type: "openai",
    base_url: "https://api.openai.com/v1",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    name: "Anthropic",
    provider_type: "anthropic",
    base_url: "https://api.anthropic.com",
  },
  {
    id: "gemini",
    label: "Google Gemini",
    name: "Google Gemini",
    provider_type: "gemini",
    base_url: "https://generativelanguage.googleapis.com/v1beta",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    name: "DeepSeek",
    provider_type: "openai_compatible",
    base_url: "https://api.deepseek.com/v1",
  },
  {
    id: "openrouter",
    label: "OpenRouter",
    name: "OpenRouter",
    provider_type: "openai_compatible",
    base_url: "https://openrouter.ai/api/v1",
  },
  {
    id: "siliconflow",
    label: "硅基流动",
    name: "SiliconFlow",
    provider_type: "openai_compatible",
    base_url: "https://api.siliconflow.cn/v1",
  },
  {
    id: "volcengine",
    label: "火山方舟",
    name: "Volcengine Ark",
    provider_type: "openai_compatible",
    base_url: "https://ark.cn-beijing.volces.com/api/v3",
  },
  {
    id: "relay",
    label: "通用中转站",
    name: "Relay",
    provider_type: "openai_compatible",
    base_url: "https://your-relay.example.com/v1",
  },
];

function providerTypeLabel(providerType: string): string {
  switch (providerType) {
    case "openai":
      return "OpenAI";
    case "openai_compatible":
      return "OpenAI 兼容";
    case "openai_compatible_responses":
      return "OpenAI Responses";
    case "openai_codex_oauth":
      return "Codex OAuth";
    case "anthropic":
      return "Anthropic";
    case "gemini":
      return "Google Gemini";
    default:
      return providerType;
  }
}

function providerHealthChip(
  p: ProviderSummary,
  t: (key: string, params?: Record<string, string | number>) => string,
): {
  color: "success" | "warning" | "error" | "default";
  label: string;
  detail: string | null;
} {
  if (!p.enabled) {
    return { color: "default", label: t("已停用"), detail: null };
  }
  const now = Date.now();
  const retryAt =
    p.health_summary?.open_until_ms ?? p.routing_availability?.retry_at_ms ?? null;
  if (retryAt && retryAt > now) {
    const secs = Math.max(1, Math.ceil((retryAt - now) / 1000));
    return {
      color: "warning",
      label: t("冷却 {{secs}}s", { secs }),
      detail: formatDateTime(retryAt),
    };
  }
  if (p.routing_availability && !p.routing_availability.available) {
    return {
      color: "warning",
      label: t("暂不可用"),
      detail: routingAvailabilityLabel(p.routing_availability),
    };
  }
  if ((p.health_summary?.consecutive_failures ?? 0) > 0) {
    return {
      color: "warning",
      label: t("波动"),
      detail: t("连续失败 {{count}} 次", {
        count: p.health_summary?.consecutive_failures ?? 0,
      }),
    };
  }
  return { color: "success", label: t("正常"), detail: null };
}

function keyStrategyHelperText(strategy: KeySelectionStrategy): string {
  if (strategy === "round_robin") {
    return "每次请求轮换下一把可用 Key（同会话内也按请求轮询），最适合分散限流与均摊配额。";
  }
  if (strategy === "sticky_round_robin") {
    return "新会话轮流分配 Key，同一会话内优先复用同一把 Key，适合提高 Prompt Cache 命中率。";
  }
  if (strategy === "ordered") {
    return "优先使用排在最前的可用 Key，故障或限流时自动切到备用 Key。";
  }
  if (strategy === "quota_priority") {
    return "优先调度剩余额度比例最高的健康账号（适合 Codex OAuth 多账号池）。";
  }
  return "当前保留旧版加权配置，切换为其他策略后将按新规则生效。";
}

function keyProbeChipMeta(
  result: UpstreamKeyTestResult,
  t: (key: string, params?: Record<string, string | number>) => string,
): { color: "success" | "warning" | "error"; label: string } {
  if (result.ok) {
    const models =
      result.model_count !== null
        ? ` · ${t("{{count}} 模型", { count: result.model_count })}`
        : "";
    return {
      color: "success",
      label: `${result.status ?? 200} · ${formatMs(result.latency_ms)}${models}`,
    };
  }
  if (result.category === "auth") {
    return {
      color: "error",
      label: `${result.status ?? 401} · ${t("鉴权失败")}`,
    };
  }
  if (result.category === "quota") {
    return {
      color: "warning",
      label: `${result.status ?? 429} · ${t("限流/额度")}`,
    };
  }
  if (result.category === "endpoint_unsupported") {
    return {
      color: "warning",
      label: `${result.status ?? 404} · ${t("未开放 /models")}`,
    };
  }
  if (result.category === "timeout") {
    return { color: "error", label: t("请求超时") };
  }
  if (result.category === "network") {
    return { color: "error", label: t("连接失败") };
  }
  return {
    color: "error",
    label: result.status
      ? `HTTP ${result.status} · ${formatMs(result.latency_ms)}`
      : t("测活失败"),
  };
}

function keyCooldownSummary(
  key: UpstreamKeyMeta,
  t: (key: string, params?: Record<string, string | number>) => string,
): string | null {
  if (!key.enabled) return null;
  const parts: string[] = [];
  if (key.quota?.cooldown_until_ms) {
    parts.push(
      t("限流冷却至 {{time}}", {
        time: formatDateTime(key.quota.cooldown_until_ms),
      }),
    );
  }
  if (key.health?.open_until_ms) {
    parts.push(
      t("熔断至 {{time}}", { time: formatDateTime(key.health.open_until_ms) }),
    );
  }
  if (
    !parts.length &&
    key.routing_availability &&
    !key.routing_availability.available
  ) {
    parts.push(routingAvailabilityLabel(key.routing_availability));
  }
  return parts.length ? parts.join(" · ") : null;
}
const row = {
  display: "flex",
  alignItems: "center",
  gap: 1,
  minWidth: 0,
  flexWrap: "wrap",
} as const;
const grid = {
  display: "grid",
  gap: 1.5,
  gridTemplateColumns: { xs: "1fr", sm: "1fr 1fr" },
};
interface Props {
  settings: ConnectionSettings;
  items: ProviderWorkspace[];
  loading?: boolean;
  onRefresh: (message?: string) => Promise<void>;
  onMessage: (message: string) => void;
}

const UPSTREAM_TOGGLE_COOLDOWN_MS = 3000;

export function ProvidersPage(
  props: Props & { onToggleEnabled: (id: number, enabled: boolean) => Promise<void> },
) {
  const { t } = useI18n();
  const headerSlot = usePageHeaderSlot();
  const [params, setParams] = useSearchParams();
  const id = Number(params.get("provider_id")) || null;
  const tab = ["connection", "advanced", "runtime"].includes(
    params.get("tab") ?? "",
  )
    ? params.get("tab")!
    : "connection";
  const [create, setCreate] = useState(false);
  const [cloneSource, setCloneSource] = useState<ProviderWorkspace | null>(null);
  const [cloningId, setCloningId] = useState<number | null>(null);
  const [searchQuery, setSearchQuery] = useState("");
  const [typeFilter, setTypeFilter] = useState("all");
  const [statusFilter, setStatusFilter] = useState("all");
  const [pendingEnabled, setPendingEnabled] = useState<Partial<Record<number, boolean | null>>>({});

  const startClone = async (providerId: number) => {
    if (cloningId !== null) return;
    setCloningId(providerId);
    try {
      const detail = await api.loadUpstreamConfig(props.settings, providerId);
      setCloneSource(detail);
      setCreate(true);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      props.onMessage(`${t("加载待克隆上游失败。")} ${message}`);
    } finally {
      setCloningId(null);
    }
  };

  const filteredItems = props.items.filter(({ provider: p }) => {
    const q = searchQuery.trim().toLowerCase();
    if (
      q &&
      !p.name.toLowerCase().includes(q) &&
      !p.provider_type.toLowerCase().includes(q) &&
      !providerTypeLabel(p.provider_type).toLowerCase().includes(q)
    ) {
      return false;
    }
    if (typeFilter !== "all" && p.provider_type !== typeFilter) return false;
    if (statusFilter === "enabled" && !p.enabled) return false;
    if (statusFilter === "disabled" && p.enabled) return false;
    if (statusFilter === "issue") {
      if (!p.enabled) return false;
      const chip = providerHealthChip(p, t);
      if (chip.color === "success") return false;
    }
    return true;
  });
  const toggleLocks = useRef(new Map<number, { timeout?: number }>());
  useEffect(() => {
    const locks = toggleLocks.current;
    return () => {
      for (const lock of locks.values()) window.clearTimeout(lock.timeout);
      locks.clear();
    };
  }, []);
  const toggleEnabled = async (providerId: number, enabled: boolean) => {
    const locks = toggleLocks.current;
    if (locks.has(providerId)) return;
    const startedAt = Date.now();
    const lock: { timeout?: number } = {};
    locks.set(providerId, lock);
    setPendingEnabled((current) => ({ ...current, [providerId]: enabled }));
    try {
      await props.onToggleEnabled(providerId, enabled);
    } catch (error) {
      if (locks.get(providerId) !== lock) return;
      setPendingEnabled((current) => ({ ...current, [providerId]: null }));
      const message = error instanceof Error ? error.message : String(error);
      props.onMessage(`${t("切换上游状态失败。")} ${message}`);
    } finally {
      if (locks.get(providerId) === lock) {
        lock.timeout = window.setTimeout(() => {
          locks.delete(providerId);
          setPendingEnabled((current) => {
            const next = { ...current };
            delete next[providerId];
            return next;
          });
        }, Math.max(0, UPSTREAM_TOGGLE_COOLDOWN_MS - (Date.now() - startedAt)));
      }
    }
  };
  const open = (id: number | null, options?: NavigateOptions) =>
    setParams((current) => {
      const next = new URLSearchParams(current);
      if (id === null) next.delete("provider_id");
      else next.set("provider_id", String(id));
      next.delete("tab");
      return next;
    }, options);
  const headerActions = (
    <Stack direction="row" sx={{ alignItems: "center", gap: 1, flexWrap: "wrap" }}>
      <Button
        variant="outlined"
        onClick={() => void props.onRefresh()}
        disabled={props.loading}
      >
        <RefreshCw fontSize="small" />
        {t("刷新")}
      </Button>
      <Button variant="contained" onClick={() => setCreate(true)}>
        <Plus fontSize="small" />
        {t("新增上游")}
      </Button>
    </Stack>
  );
  return (
    <Stack spacing={1.5}>
      {headerSlot ? (
        createPortal(headerActions, headerSlot)
      ) : (
        <Stack
          component="header"
          direction="row"
          sx={{ justifyContent: "flex-end", flexWrap: "wrap", gap: 1.5 }}
        >
          {headerActions}
        </Stack>
      )}
      <Stack
        direction={{ xs: "column", sm: "row" }}
        spacing={1}
        sx={{ alignItems: { sm: "center" }, flexWrap: "wrap" }}
      >
        <TextField
          size="small"
          fullWidth={false}
          label={t("搜索上游")}
          placeholder={t("按名称或协议筛选")}
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
          sx={{
            flex: { sm: "1 1 220px" },
            maxWidth: { sm: 320 },
            width: { xs: "100%", sm: "auto" },
          }}
        />
        <TextField
          select
          size="small"
          fullWidth={false}
          label={t("协议")}
          value={typeFilter}
          onChange={(e) => setTypeFilter(e.target.value)}
          sx={{ width: { xs: "100%", sm: 224 }, flexShrink: 0 }}
        >
          <MenuItem value="all">{t("全部协议")}</MenuItem>
          {providerTypes.map(([v, l]) => (
            <MenuItem key={v} value={v}>
              {l}
            </MenuItem>
          ))}
        </TextField>
        <TextField
          select
          size="small"
          fullWidth={false}
          label={t("健康筛选")}
          value={statusFilter}
          onChange={(e) => setStatusFilter(e.target.value)}
          sx={{ width: { xs: "100%", sm: 144 }, flexShrink: 0 }}
        >
          <MenuItem value="all">{t("全部状态")}</MenuItem>
          <MenuItem value="enabled">{t("已启用")}</MenuItem>
          <MenuItem value="issue">{t("异常/冷却")}</MenuItem>
          <MenuItem value="disabled">{t("已停用")}</MenuItem>
        </TextField>
        {searchQuery || typeFilter !== "all" || statusFilter !== "all" ? (
          <Button
            variant="text"
            size="small"
            onClick={() => {
              setSearchQuery("");
              setTypeFilter("all");
              setStatusFilter("all");
            }}
          >
            {t("清空筛选")}
          </Button>
        ) : null}
      </Stack>
      <TableContainer component={Paper} variant="outlined" sx={{ borderRadius: 2 }}>
        <Table
          size="small"
          aria-label={t("上游列表")}
          sx={{ minWidth: 840, "& .MuiTableCell-root": { py: 1.4, px: 2.25 } }}
        >
          <TableHead>
            <TableRow>
              {(
                [
                  ["名称", "left"],
                  ["协议", "left"],
                  ["健康 / 延迟", "left"],
                  ["地址数", "right"],
                  ["凭据数", "right"],
                  ["模型数", "right"],
                  ["总用量", "right"],
                  ["状态", "center"],
                  ["管理", "right"],
                ] as const
              ).map(([label, align]) => (
                <TableCell key={label} align={align}>
                  {t(label)}
                </TableCell>
              ))}
            </TableRow>
          </TableHead>
          <TableBody>
            {!filteredItems.length ? (
              <TableRow>
                <TableCell colSpan={9} align="center" sx={{ py: 6 }}>
                  {props.loading ? (
                    <CircularProgress size={24} aria-label={t("加载中")} />
                  ) : props.items.length > 0 ? (
                    <Typography color="text.secondary">
                      {t("当前筛选条件下没有匹配的上游。")}
                    </Typography>
                  ) : (
                    <>
                      <Typography variant="subtitle1">{t("暂无上游")}</Typography>
                      <Typography color="text.secondary" sx={{ mt: 1 }}>
                        {t("添加服务地址和凭据以连接模型服务。")}
                      </Typography>
                    </>
                  )}
                </TableCell>
              </TableRow>
            ) : null}
            {filteredItems.map(({ provider: p }) => {
              const healthChip = providerHealthChip(p, t);
              const latencyMs = p.health_summary?.latency_ewma_ms ?? null;
              return (
              <TableRow key={p.id} hover>
                <TableCell
                  sx={{
                    fontWeight: 500,
                    maxWidth: 280,
                    overflowWrap: "anywhere",
                  }}
                >
                  <Stack direction="row" spacing={0.75} sx={{ alignItems: "center", flexWrap: "wrap" }}>
                    <Typography component="span" variant="body2" sx={{ fontWeight: 500 }}>
                      {p.name}
                    </Typography>
                    {p.cost_multiplier && p.cost_multiplier !== "1" ? (
                      <Chip
                        size="small"
                        variant="outlined"
                        label={`×${p.cost_multiplier}`}
                        title={t("计费倍率")}
                        sx={{ height: 18, fontSize: 11, "& .MuiChip-label": { px: 0.6 } }}
                      />
                    ) : null}
                    {p.proxy_url ? (
                      <Chip
                        size="small"
                        variant="outlined"
                        label={p.proxy_url === "direct" ? t("直连") : t("代理")}
                        title={p.proxy_url}
                        sx={{ height: 18, fontSize: 11, "& .MuiChip-label": { px: 0.6 } }}
                      />
                    ) : null}
                  </Stack>
                </TableCell>
                <TableCell>
                  <Chip
                    variant="filled"
                    label={t(providerTypeLabel(p.provider_type))}
                    title={p.provider_type}
                    sx={{
                      height: 22,
                      borderRadius: "4px",
                      fontSize: 11,
                      bgcolor: "action.selected",
                      color: "text.secondary",
                      "& .MuiChip-label": { px: 0.85 },
                    }}
                  />
                </TableCell>
                <TableCell>
                  <Stack direction="row" spacing={0.75} sx={{ alignItems: "center", flexWrap: "wrap" }}>
                    <Chip
                      size="small"
                      color={healthChip.color}
                      label={healthChip.label}
                      title={healthChip.detail ?? undefined}
                      sx={{ height: 20, fontSize: 11 }}
                    />
                    {latencyMs !== null ? (
                      <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{ fontVariantNumeric: "tabular-nums" }}
                      >
                        {formatMs(latencyMs)}
                      </Typography>
                    ) : null}
                  </Stack>
                </TableCell>
                <TableCell align="right" sx={{ color: "text.secondary" }}>
                  {p.endpoint_count ?? 0}
                </TableCell>
                <TableCell align="right" sx={{ color: "text.secondary" }}>
                  {p.key_count ?? 0}
                </TableCell>
                <TableCell align="right" sx={{ color: "text.secondary" }}>
                  {p.model_count ?? 0}
                </TableCell>
                <TableCell
                  align="right"
                  sx={{ fontWeight: 500, fontVariantNumeric: "tabular-nums" }}
                  title={
                    p.usage
                      ? `${t("请求")}: ${p.usage.request_count} · ${t("输入")}: ${p.usage.input_tokens} · ${t("输出")}: ${p.usage.output_tokens} · ${t("缓存读")}: ${p.usage.cache_read_input_tokens}`
                      : undefined
                  }
                >
                  {p.usage ? formatCompactInteger(p.usage.total_tokens) : "—"}
                </TableCell>
                <TableCell align="center">
                  <Switch
                    size="small"
                    checked={pendingEnabled[p.id] ?? p.enabled}
                    disabled={pendingEnabled[p.id] !== undefined}
                    color={pendingEnabled[p.id] !== undefined ? "default" : "primary"}
                    title={t(
                      pendingEnabled[p.id] !== undefined
                        ? "处理中…"
                        : !p.enabled
                          ? "停用"
                          : p.routing_availability?.available
                            ? "可用"
                            : "暂不可用",
                    )}
                    slotProps={{
                      input: { role: "switch", "aria-label": t("启用上游 {{name}}", { name: p.name }) },
                    }}
                    onChange={(event) => void toggleEnabled(p.id, event.target.checked)}
                  />
                </TableCell>
                <TableCell align="right">
                  <Stack direction="row" spacing={0.5} sx={{ justifyContent: "flex-end", alignItems: "center" }}>
                    <Tooltip title={t("克隆上游配置")}>
                      <IconButton
                        size="small"
                        aria-label={t("克隆上游 {{name}}", { name: p.name })}
                        disabled={cloningId !== null}
                        onClick={() => void startClone(p.id)}
                      >
                        <ContentCopyOutlined fontSize="inherit" />
                      </IconButton>
                    </Tooltip>
                    <Button
                      variant="text"
                      size="small"
                      sx={{ minWidth: 0, px: 1, fontSize: 12 }}
                      onClick={() => open(p.id)}
                    >
                      {t("管理")}
                    </Button>
                  </Stack>
                </TableCell>
              </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </TableContainer>
      {create ? (
        <CreateUpstream
          {...props}
          cloneSource={cloneSource}
          onClose={() => {
            setCreate(false);
            setCloneSource(null);
          }}
          onCreated={(id) => {
            setCreate(false);
            setCloneSource(null);
            open(id);
          }}
        />
      ) : null}
      {id ? (
        <UpstreamDetail
          key={`${props.settings.apiBase}:${id}`}
          {...props}
          id={id}
          tab={tab}
          setTab={(tab) =>
            setParams((current) => {
              const next = new URLSearchParams(current);
              next.set("tab", tab);
              return next;
            })
          }
          onClose={(options) => open(null, options)}
        />
      ) : null}
    </Stack>
  );
}

function CreateUpstream(
  props: Props & {
    cloneSource?: ProviderWorkspace | null;
    onClose: () => void;
    onCreated: (id: number) => void;
  },
) {
  const { t } = useI18n();
  const src = props.cloneSource ?? null;
  const [type, setType] = useState(src?.provider.provider_type ?? "openai_compatible");
  const [busy, setBusy] = useState(false);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [modelsFetched, setModelsFetched] = useState(false);
  const [manualModelsOpen, setManualModelsOpen] = useState(false);
  const [remoteModels, setRemoteModels] = useState<string[]>([]);
  const [customModels, setCustomModels] = useState<string[]>([]);
  const [selectedModels, setSelectedModels] = useState<Set<string>>(
    () => new Set(),
  );
  const [error, setError] = useState("");
  const [name, setName] = useState(src ? `${src.provider.name} (${t("副本")})` : "");
  const [urls, setUrls] = useState(() =>
    src && src.endpoints.length > 0
      ? createUpstreamEntryDraft(src.endpoints.map((ep) => ep.base_url))
      : createUpstreamEntryDraft(),
  );
  const [secrets, setSecrets] = useState(createUpstreamEntryDraft);
  const [keyStrategy, setKeyStrategy] = useState<KeySelectionStrategy>(
    src?.provider.key_selection_strategy &&
      src.provider.key_selection_strategy !== "weighted"
      ? src.provider.key_selection_strategy
      : "round_robin",
  );
  const [proxyUrl, setProxyUrl] = useState(
    src?.provider.proxy_url && !src.provider.proxy_url.includes("****")
      ? src.provider.proxy_url
      : "",
  );
  const [costMultiplier, setCostMultiplier] = useState(
    src?.provider.cost_multiplier ?? "",
  );
  const oauth = type === "openai_codex_oauth";
  const formLocked = busy || fetchingModels;
  const resetModelPreview = () => {
    setModelsFetched(false);
    setManualModelsOpen(false);
    setRemoteModels([]);
    setCustomModels([]);
    setSelectedModels(new Set());
  };
  const fetchRemoteModels = async () => {
    if (formLocked || oauth) return;
    setError("");
    const nextUrls = commitUpstreamEntryDraft("address", urls, {
      required: true,
    });
    const nextSecrets = commitUpstreamEntryDraft("key", secrets, {
      required: true,
    });
    setUrls(nextUrls);
    setSecrets(nextSecrets);
    if (nextUrls.error || nextSecrets.error) return;
    setFetchingModels(true);
    try {
      const preview = await api.previewDraftUpstreamModels(props.settings, {
        provider_type: type,
        endpoints: nextUrls.entries.map((entry) => entry.value),
        keys: nextSecrets.entries.map((entry) => entry.value),
        ...(proxyUrl.trim() ? { proxy_url: proxyUrl.trim() } : {}),
        ...(src?.provider.request_overrides
          ? { request_overrides: src.provider.request_overrides }
          : {}),
      });
      const remoteSet = new Set(preview.models);
      const customSet = new Set(customModels);
      setRemoteModels(preview.models);
      setSelectedModels(
        (current) =>
          new Set(
            [...current].filter(
              (item) => remoteSet.has(item) || customSet.has(item),
            ),
          ),
      );
      setModelsFetched(true);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setFetchingModels(false);
    }
  };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (formLocked) return;
    setError("");
    const nextUrls = commitUpstreamEntryDraft("address", urls, {
      required: true,
    });
    const nextSecrets = !oauth
      ? commitUpstreamEntryDraft("key", secrets, { required: true })
      : secrets;
    setUrls(nextUrls);
    if (!oauth) setSecrets(nextSecrets);
    if (nextUrls.error || (!oauth && nextSecrets.error)) return;
    setBusy(true);
    try {
      const chosenModels = !oauth ? [...selectedModels] : [];
      const result = await api.createProvider(props.settings, {
        name: name.trim(),
        provider_type: type,
        key_selection_strategy: keyStrategy,
        ...(proxyUrl.trim() ? { proxy_url: proxyUrl.trim() } : {}),
        ...(costMultiplier.trim()
          ? { cost_multiplier: costMultiplier.trim() }
          : {}),
        ...(src?.provider.request_overrides
          ? { request_overrides: src.provider.request_overrides }
          : {}),
        ...(chosenModels.length > 0 ? { models: chosenModels } : {}),
        endpoints: nextUrls.entries.map(({ value: base_url }, i) => ({
          name: i ? "备用地址" : "主地址",
          base_url,
          enabled: true,
          priority: i * 10,
          weight: 1,
        })),
        keys: oauth
          ? []
          : nextSecrets.entries.map(({ value: secret }, i) => ({
              name: `Key ${i + 1}`,
              secret,
              enabled: true,
              priority: i * 10,
              weight: 1,
            })),
      });
      await props.onRefresh();
      props.onCreated(result.id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Drawer
      anchor="right"
      open={true}
      onClose={() => {
        if (!formLocked) props.onClose();
      }}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": t("新增上游"),
          sx: { width: { xs: "100%", sm: 720 }, maxWidth: "100%" },
        },
      }}
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "flex-start",
          gap: 2,
          p: 3,
          borderBottom: 1,
          borderColor: "divider",
        }}
      >
        <Box sx={{ flex: 1, minWidth: 0 }}>
          <Typography
            component="h2"
            variant="h2"
            sx={{ overflowWrap: "anywhere" }}
          >
            {t("新增上游")}
          </Typography>
          <Typography color="text.secondary" sx={{ mt: 1 }}>
            {t("填写连接信息，获取并筛选要保留的模型后创建上游。")}
          </Typography>
        </Box>
        <IconButton
          aria-label={t("关闭")}
          disabled={formLocked}
          onClick={() => {
            if (!formLocked) props.onClose();
          }}
        >
          <CloseOutlined />
        </IconButton>
      </Box>
      <Box
        sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
      >
        <Stack component="form" spacing={2} onSubmit={submit}>
          {error ? <Alert severity="error">{error}</Alert> : null}
          {!src ? (
            <Stack spacing={0.75}>
              <Typography variant="caption" color="text.secondary">
                {t("常用厂商预设（点击快速填充）")}
              </Typography>
              <Stack direction="row" useFlexGap spacing={0.75} sx={{ flexWrap: "wrap" }}>
                {PROVIDER_PRESETS.map((preset) => (
                  <Chip
                    key={preset.id}
                    size="small"
                    variant="outlined"
                    label={t(preset.label)}
                    disabled={formLocked}
                    onClick={() => {
                      setName((current) => current.trim() || preset.name);
                      setType(preset.provider_type);
                      setUrls(createUpstreamEntryDraft([preset.base_url]));
                      resetModelPreview();
                    }}
                  />
                ))}
              </Stack>
            </Stack>
          ) : null}
          {src ? (
            <Alert severity="info">
              {t("已从「{{name}}」克隆协议、地址与高级规则；出于安全考虑，请重新填写 API Key。", {
                name: src.provider.name,
              })}
            </Alert>
          ) : null}
          <TextField
            label={t("名称")}
            required
            value={name}
            disabled={formLocked}
            onChange={(e) => setName(e.target.value)}
          />
          <TextField
            select
            label={t("类型")}
            value={type}
            disabled={formLocked}
            onChange={(e) => {
              setType(e.target.value);
              resetModelPreview();
              if (e.target.value === "openai_codex_oauth")
                setUrls(createUpstreamEntryDraft([
                  "https://chatgpt.com/backend-api/codex",
                ]));
              else if (e.target.value === "anthropic")
                setUrls(createUpstreamEntryDraft(["https://api.anthropic.com"]));
              else if (e.target.value === "gemini")
                setUrls(
                  createUpstreamEntryDraft([
                    "https://generativelanguage.googleapis.com/v1beta",
                  ]),
                );
            }}
          >
            {providerTypes.map(([v, l]) => (
              <MenuItem key={v} value={v}>
                {l}
              </MenuItem>
            ))}
          </TextField>
          <Typography variant="body2" color="text.secondary">
            {t(
              type === "openai_codex_oauth"
                ? "创建后登录 ChatGPT Codex 账号，仅支持 Responses 协议。"
                : type === "openai_compatible_responses"
                  ? "仅支持 Responses 协议。"
                  : type === "anthropic"
                    ? "支持 Anthropic Messages 原生协议。官方地址自动使用 x-api-key，兼容中转自动使用 Bearer。"
                    : type === "gemini"
                      ? "支持 Google Gemini 原生协议，上游鉴权使用 x-goog-api-key。"
                      : "支持 OpenAI 兼容协议。",
            )}
          </Typography>
          <UpstreamEntryField
            kind="address"
            draft={urls}
            disabled={formLocked}
            onChange={setUrls}
          />
          {!oauth ? (
            <>
              <UpstreamEntryField
                kind="key"
                draft={secrets}
                disabled={formLocked}
                onChange={setSecrets}
              />
              <TextField
                select
                size="small"
                label={t("Key 使用方式")}
                value={keyStrategy}
                disabled={formLocked}
                helperText={t(keyStrategyHelperText(keyStrategy))}
                onChange={(e) =>
                  setKeyStrategy(e.target.value as KeySelectionStrategy)
                }
              >
                <MenuItem value="round_robin">{t("按请求轮询（默认）")}</MenuItem>
                <MenuItem value="sticky_round_robin">
                  {t("按会话轮询（同会话复用）")}
                </MenuItem>
                <MenuItem value="ordered">{t("主备顺序")}</MenuItem>
              </TextField>
            </>
          ) : null}
          <Box sx={grid}>
            <TextField
              size="small"
              label={t("出站代理（可选）")}
              placeholder="http://127.0.0.1:7890 / socks5h://... / direct"
              value={proxyUrl}
              disabled={formLocked}
              helperText={t("留空继承全局代理，填 direct 跳过全局代理")}
              onChange={(e) => setProxyUrl(e.target.value)}
            />
            <TextField
              size="small"
              label={t("计费倍率（可选）")}
              placeholder="1"
              value={costMultiplier}
              disabled={formLocked}
              helperText={t("中转折扣或加价倍率，例如 0.5 / 1.2")}
              onChange={(e) => setCostMultiplier(e.target.value)}
            />
          </Box>
          {!oauth ? (
            <Stack
              component="section"
              spacing={1.25}
              sx={{ pt: 1.5, borderTop: 1, borderColor: "divider" }}
            >
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 1,
                  flexWrap: "wrap",
                }}
              >
                <Typography component="h3" variant="subtitle2">
                  {t("模型选择")}
                </Typography>
                <Stack direction="row" spacing={1} sx={{ flexWrap: "wrap" }}>
                  {!modelsFetched && !manualModelsOpen ? (
                    <Button
                      size="small"
                      variant="text"
                      disabled={formLocked}
                      onClick={() => setManualModelsOpen(true)}
                    >
                      {t("手动输入模型")}
                    </Button>
                  ) : null}
                  <Button
                    size="small"
                    variant="outlined"
                    loading={fetchingModels}
                    disabled={formLocked}
                    startIcon={<RefreshCw fontSize="small" />}
                    onClick={() => void fetchRemoteModels()}
                  >
                    {t(modelsFetched ? "重新获取模型" : "获取模型")}
                  </Button>
                </Stack>
              </Box>
              {modelsFetched || manualModelsOpen ? (
                <UpstreamModelPicker
                  key={type}
                  remoteModels={remoteModels}
                  customModels={customModels}
                  selectedModels={selectedModels}
                  disabled={formLocked}
                  onChangeSelected={setSelectedModels}
                  onAddCustomModels={(names) =>
                    setCustomModels((current) => [
                      ...new Set([...current, ...names]),
                    ])
                  }
                />
              ) : (
                <Typography variant="body2" color="text.secondary">
                  {t(
                    "点击「获取模型」拉取上游可用模型并勾选需要保留的项；也可直接创建上游后稍后配置。",
                  )}
                </Typography>
              )}
              {modelsFetched &&
              remoteModels.length > 0 &&
              selectedModels.size === 0 ? (
                <Typography variant="caption" color="text.secondary">
                  {t("当前未勾选任何模型，创建后将暂不导入模型。")}
                </Typography>
              ) : null}
            </Stack>
          ) : null}
          <Button
            loading={Boolean(busy)}
            type="submit"
            variant="contained"
            disabled={formLocked}
          >
            {busy
              ? t("处理中…")
              : !oauth && selectedModels.size > 0
                ? t("创建上游（保留 {{count}} 个模型）", {
                    count: selectedModels.size,
                  })
                : t("创建上游")}
          </Button>
        </Stack>
      </Box>
    </Drawer>
  );
}

function UpstreamDetail(
  props: Props & {
    id: number;
    tab: string;
    setTab: (tab: string) => void;
    onClose: (options?: NavigateOptions) => void;
  },
) {
  const { t } = useI18n();
  const [config, setConfig] = useState<ProviderWorkspace | null>(null);
  const [system, setSystem] = useState<SystemConfigResponse | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [dirty, setDirty] = useState<Record<string, boolean>>({});
  const [discard, setDiscard] = useState(false);
  const [deleteConfirmation, setDeleteConfirmation] = useState<{
    error: string;
  } | null>(null);
  const [menu, setMenu] = useState<HTMLElement | null>(null);
  const active = useRef(true);
  const deletionStatus = useRef<"idle" | "pending" | "deleted">("idle");
  const hasDirty = Object.values(dirty).some(Boolean);
  const dataRouter = useContext(UNSAFE_DataRouterContext);
  const mark = (section: string, value: boolean) =>
    setDirty((d) => ({ ...d, [section]: value }));
  const refresh = async () => {
    const data = await api.loadUpstreamConfig(props.settings, props.id);
    if (active.current) setConfig(data);
  };
  useEffect(() => {
    active.current = true;
    void Promise.all([
      api.loadUpstreamConfig(props.settings, props.id),
      api.loadSystemConfig(props.settings),
    ])
      .then(([c, s]) => {
        if (active.current) {
          setConfig(c);
          setSystem(s);
        }
      })
      .catch((e) => {
        if (active.current) setError(String(e));
      });
    return () => {
      active.current = false;
    };
  }, [props.id, props.settings]);
  useEffect(() => {
    const handler = (e: BeforeUnloadEvent) => {
      if (hasDirty) {
        e.preventDefault();
        e.returnValue = "";
      }
    };
    window.addEventListener("beforeunload", handler);
    return () => window.removeEventListener("beforeunload", handler);
  }, [hasDirty]);
  const run = async (operation: () => Promise<unknown>, section?: string) => {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await operation();
      if (section) mark(section, false);
      if (active.current) {
        await refresh();
        await props.onRefresh();
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      throw e;
    } finally {
      setBusy(false);
    }
  };
  const action = (operation: () => Promise<unknown>, section?: string) =>
    void run(operation, section).catch(() => {});
  const confirmDeletion = async () => {
    if (busy || deletionStatus.current !== "idle") return;
    deletionStatus.current = "pending";
    setBusy(true);
    setDeleteConfirmation({ error: "" });
    try {
      await api.deleteProvider(props.settings, props.id);
    } catch (e) {
      deletionStatus.current = "idle";
      setDeleteConfirmation({
        error: e instanceof Error ? e.message : String(e),
      });
      setBusy(false);
      return;
    }

    if (!active.current) return;
    // The router reads the blocker before React commits state updates.
    deletionStatus.current = "deleted";
    props.onClose({ replace: true });
    void props.onRefresh();
  };
  return (
    <Drawer
      anchor="right"
      open={true}
      onClose={() => {
        if (!busy) {
          if (hasDirty && !dataRouter) setDiscard(true);
          else props.onClose();
        }
      }}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": t(config?.provider.name ?? "上游详情"),
          sx: { width: { xs: "100%", sm: 720 }, maxWidth: "100%" },
        },
      }}
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "flex-start",
          gap: 2,
          p: 3,
          borderBottom: 1,
          borderColor: "divider",
        }}
      >
        <Box sx={{ flex: 1, minWidth: 0 }}>
          <Typography
            component="h2"
            variant="h2"
            sx={{ overflowWrap: "anywhere" }}
          >
            {t(config?.provider.name ?? "上游详情")}
          </Typography>
        </Box>
        <IconButton
          aria-label={t("关闭")}
          onClick={() => {
            if (!busy) {
              if (hasDirty && !dataRouter) setDiscard(true);
              else props.onClose();
            }
          }}
        >
          <CloseOutlined />
        </IconButton>
      </Box>
      {
        <Box sx={{ ...row, px: 2, borderBottom: 1, borderColor: "divider" }}>
          <Tabs
            value={props.tab}
            onChange={(_, v) => props.setTab(v)}
            variant="scrollable"
            scrollButtons="auto"
            sx={{ flex: 1 }}
          >
            {[
              ["connection", "连接"],
              ["advanced", "高级设置"],
              ["runtime", "状态 / 调试"],
            ].map(([v, l]) => (
              <Tab
                key={v}
                value={v}
                id={`upstream-tab-${v}`}
                aria-controls={`upstream-panel-${v}`}
                label={t(l)}
              />
            ))}
          </Tabs>
          <IconButton
            aria-label={t("更多操作")}
            disabled={busy}
            onClick={(e) => setMenu(e.currentTarget)}
          >
            <MoreHorizontal />
          </IconButton>
          <Menu anchorEl={menu} open={!!menu} onClose={() => setMenu(null)}>
            <MenuItem
              onClick={() => {
                setMenu(null);
                setDeleteConfirmation({ error: "" });
              }}
            >
              {t("删除整个上游")}
            </MenuItem>
          </Menu>
        </Box>
      }
      <Box
        sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
      >
        {dataRouter ? (
          <UnsavedNavigationGuard
            shouldBlock={() =>
              deletionStatus.current !== "deleted" && (hasDirty || busy)
            }
            busy={busy}
            id={props.id}
            showConfirmation={deleteConfirmation === null}
          />
        ) : null}
        {error ? (
          <Alert severity="error" sx={{ mb: 2 }}>
            {error}
          </Alert>
        ) : null}
        {!config ? (
          <CircularProgress size={24} />
        ) : (
          <>
            <Box
              role="tabpanel"
              id="upstream-panel-connection"
              aria-labelledby="upstream-tab-connection"
              hidden={props.tab !== "connection"}
            >
              <ConnectionEditor
                config={config}
                settings={props.settings}
                busy={busy}
                run={run}
                action={action}
                mark={mark}
                onMessage={props.onMessage}
              />
            </Box>
            <Box
              role="tabpanel"
              id="upstream-panel-advanced"
              aria-labelledby="upstream-tab-advanced"
              hidden={props.tab !== "advanced"}
            >
              <AdvancedEditor
                config={config}
                system={system}
                settings={props.settings}
                busy={busy}
                run={run}
                mark={mark}
              />
            </Box>
            {props.tab === "runtime" ? (
              <Box
                role="tabpanel"
                id="upstream-panel-runtime"
                aria-labelledby="upstream-tab-runtime"
              >
                <RuntimePanel settings={props.settings} id={props.id} />
              </Box>
            ) : null}
          </>
        )}
        <Dialog
          open={discard}
          onClose={busy ? undefined : () => setDiscard(false)}
          aria-label={t("放弃未保存的修改？")}
        >
          <DialogTitle>{t("放弃未保存的修改？")}</DialogTitle>
          <DialogContent></DialogContent>
          <DialogActions>
            <Button
              autoFocus
              variant="outlined"
              disabled={busy}
              onClick={() => setDiscard(false)}
            >
              {t("取消")}
            </Button>
            <Button
              color="error"
              loading={busy}
              onClick={() => props.onClose()}
            >
              {t("放弃修改")}
            </Button>
          </DialogActions>
        </Dialog>
        <Dialog
          open={deleteConfirmation !== null}
          onClose={busy ? undefined : () => setDeleteConfirmation(null)}
          aria-label={t("确认删除整个上游？历史数据会保留。")}
          aria-describedby={hasDirty ? "delete-upstream-draft" : undefined}
        >
          <DialogTitle>{t("确认删除整个上游？历史数据会保留。")}</DialogTitle>
          <DialogContent>
            {hasDirty ? (
              <DialogContentText id="delete-upstream-draft">
                {t("删除后，未保存的修改会丢失。")}
              </DialogContentText>
            ) : null}
            {deleteConfirmation?.error ? (
              <Alert severity="error" sx={{ mt: hasDirty ? 1 : 0 }}>
                {deleteConfirmation.error}
              </Alert>
            ) : null}
          </DialogContent>
          <DialogActions>
            <Button
              autoFocus
              variant="outlined"
              disabled={busy}
              onClick={() => setDeleteConfirmation(null)}
            >
              {t("取消")}
            </Button>
            <Button
              color="error"
              loading={busy}
              onClick={() => void confirmDeletion()}
            >
              {t("确认删除")}
            </Button>
          </DialogActions>
        </Dialog>
      </Box>
    </Drawer>
  );
}
type Run = (
  operation: () => Promise<unknown>,
  section?: string,
) => Promise<void>;
type Action = (operation: () => Promise<unknown>, section?: string) => void;
type EditorProps = {
  config: ProviderWorkspace;
  settings: ConnectionSettings;
  busy: boolean;
  run: Run;
  mark: (section: string, value: boolean) => void;
};

function ConnectionEditor({
  config,
  settings,
  busy,
  run,
  mark,
  action,
  onMessage,
}: EditorProps & { action: Action; onMessage: (message: string) => void }) {
  const { t } = useI18n();
  const p = config.provider;
  const [name, setName] = useState(p.name);
  const [type, setType] = useState(p.provider_type);
  const [enabled, setEnabled] = useState(p.enabled);
  const [edit, setEdit] = useState<string | null>(null);
  const [childDirty, setChildDirty] = useState(false);
  const [pending, setPending] = useState<string | null | undefined>(undefined);
  const [test, setTest] = useState<Record<number, string>>({});
  const [keyTests, setKeyTests] = useState<Record<number, UpstreamKeyTestResult>>({});
  const [testingKeyIds, setTestingKeyIds] = useState<Record<number, boolean>>({});
  const [togglingKeyIds, setTogglingKeyIds] = useState<Record<number, boolean>>({});
  const [batchImportOpen, setBatchImportOpen] = useState(false);
  const [syncModelsOpen, setSyncModelsOpen] = useState(false);
  const [batchTesting, setBatchTesting] = useState<{ done: number; total: number } | null>(null);
  const [removal, setRemoval] = useState<{
    label: string;
    run: () => Promise<unknown>;
  } | null>(null);
  const choose = (next: string | null) => {
    if (childDirty) setPending(next);
    else {
      if (next !== null) setBatchImportOpen(false);
      setEdit(next);
    }
  };
  const childChanged = (value: boolean) => {
    setChildDirty(value);
    mark("child", value);
  };
  const toggleSingleKey = async (key: UpstreamKeyMeta, nextEnabled: boolean) => {
    if (togglingKeyIds[key.id]) return;
    setTogglingKeyIds((current) => ({ ...current, [key.id]: true }));
    try {
      await run(
        () => api.updateProviderKey(settings, key.id, { enabled: nextEnabled }),
      );
      onMessage(
        t("Key {{name}} 已{{state}}。", {
          name: key.name,
          state: t(nextEnabled ? "启用" : "停用"),
        }),
      );
    } catch {
      // Error banner is handled by `run`.
    } finally {
      setTogglingKeyIds((current) => {
        const next = { ...current };
        delete next[key.id];
        return next;
      });
    }
  };
  const probeSingleKey = async (key: UpstreamKeyMeta) => {
    if (testingKeyIds[key.id]) return;
    setTestingKeyIds((current) => ({ ...current, [key.id]: true }));
    try {
      const result = await api.testProviderKey(settings, key.id);
      setKeyTests((current) => ({ ...current, [key.id]: result }));
    } catch (cause) {
      setKeyTests((current) => ({
        ...current,
        [key.id]: {
          ok: false,
          status: null,
          latency_ms: 0,
          category: "network",
          endpoint_id: 0,
          endpoint_name: "",
          model_count: null,
          message: cause instanceof Error ? cause.message : String(cause),
        },
      }));
    } finally {
      setTestingKeyIds((current) => {
        const next = { ...current };
        delete next[key.id];
        return next;
      });
    }
  };
  const probeAllEnabledKeys = async () => {
    const targets = config.keys.filter((item) => item.enabled);
    if (!targets.length || batchTesting) return;
    setBatchTesting({ done: 0, total: targets.length });
    const concurrency = Math.min(3, targets.length);
    let cursor = 0;
    let passed = 0;
    let failed = 0;
    const worker = async () => {
      while (cursor < targets.length) {
        const key = targets[cursor];
        cursor += 1;
        setTestingKeyIds((current) => ({ ...current, [key.id]: true }));
        try {
          const result = await api.testProviderKey(settings, key.id);
          setKeyTests((current) => ({ ...current, [key.id]: result }));
          if (result.ok) passed += 1;
          else failed += 1;
        } catch (cause) {
          failed += 1;
          setKeyTests((current) => ({
            ...current,
            [key.id]: {
              ok: false,
              status: null,
              latency_ms: 0,
              category: "network",
              endpoint_id: 0,
              endpoint_name: "",
              model_count: null,
              message: cause instanceof Error ? cause.message : String(cause),
            },
          }));
        } finally {
          setTestingKeyIds((current) => {
            const next = { ...current };
            delete next[key.id];
            return next;
          });
          setBatchTesting((current) =>
            current ? { ...current, done: current.done + 1 } : null,
          );
        }
      }
    };
    await Promise.all(Array.from({ length: concurrency }, () => worker()));
    setBatchTesting(null);
    onMessage(
      t("测活完成：{{passed}} 个通过，{{failed}} 个异常。", {
        passed,
        failed,
      }),
    );
  };
  const failedEnabledKeys = config.keys.filter((item) => {
    if (!item.enabled) return false;
    const probe = keyTests[item.id];
    return probe && !probe.ok && probe.category !== "endpoint_unsupported";
  });
  const disableFailedKeys = () => {
    if (!failedEnabledKeys.length) return;
    action(async () => {
      for (const item of failedEnabledKeys) {
        await api.updateProviderKey(settings, item.id, { enabled: false });
      }
      onMessage(
        t("已停用 {{count}} 个失效 Key。", { count: failedEnabledKeys.length }),
      );
    });
  };
  const keySummary = {
    total: config.keys.length,
    available: config.keys.filter(
      (k) => k.enabled && k.routing_availability?.available !== false,
    ).length,
    cooldown: config.keys.filter(
      (k) => k.enabled && k.routing_availability?.available === false,
    ).length,
    disabled: config.keys.filter((k) => !k.enabled).length,
  };
  const reorder = (
    kind: "keys" | "endpoints",
    index: number,
    offset: number,
  ) => {
    const ids = config[kind].map((v) => v.id);
    [ids[index], ids[index + offset]] = [ids[index + offset], ids[index]];
    action(() => api.reorderProviderChildren(settings, p.id, kind, ids));
  };
  const orderButtons = (kind: "keys" | "endpoints", index: number) => (
    <>
      <IconButton
        size="small"
        aria-label={t("上移")}
        disabled={busy || index === 0}
        onClick={() => reorder(kind, index, -1)}
      >
        <ArrowUp fontSize="small" />
      </IconButton>
      <IconButton
        size="small"
        aria-label={t("下移")}
        disabled={busy || index === config[kind].length - 1}
        onClick={() => reorder(kind, index, 1)}
      >
        <ArrowDown fontSize="small" />
      </IconButton>
    </>
  );
  return (
    <Stack spacing={2}>
      <Box
        component="form"
        onSubmit={(e) => {
          e.preventDefault();
          void run(
            () =>
              api.updateProvider(settings, p.id, {
                name,
                provider_type: type,
                enabled,
              }),
            "basic",
          ).catch(() => {});
        }}
        onChange={() => mark("basic", true)}
        sx={grid}
      >
        <TextField
          size="small"
          label={t("名称")}
          required
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <TextField
          select
          size="small"
          label={t("类型")}
          value={type}
          onChange={(e) => setType(e.target.value)}
        >
          {providerTypes.map(([v, l]) => (
            <MenuItem key={v} value={v}>
              {l}
            </MenuItem>
          ))}
        </TextField>
        <FormControlLabel
          control={
            <Checkbox checked={enabled} onChange={(_, v) => setEnabled(v)} />
          }
          label={t("启用上游")}
        />
        <Box sx={{ ...row, justifyContent: "flex-end" }}>
          <Button
            variant="text"
            onClick={() => {
              setName(p.name);
              setType(p.provider_type);
              setEnabled(p.enabled);
              mark("basic", false);
            }}
          >
            {t("取消")}
          </Button>
          <Button
            loading={Boolean(busy)}
            variant="text"
            type="submit"
            disabled={busy}
          >
            {t("保存基础信息")}
          </Button>
        </Box>
      </Box>
      <Box component="section">
        <Box sx={{ ...row, justifyContent: "space-between", mb: 0.5 }}>
          <Typography component="h3" variant="subtitle2">
            {t("服务地址")}
          </Typography>
          {
            <Button
              variant="text"
              size="small"
              onClick={() => choose("endpoint:new")}
            >
              {t("添加地址")}
            </Button>
          }
        </Box>
        {
          <>
            {config.endpoints.map((e, index) => (
              <Box key={e.id}>
                <Box
                  sx={{
                    ...row,
                    minHeight: 44,
                    borderBottom: 1,
                    borderColor: "divider",
                  }}
                  draggable={!edit}
                  onDragStart={(event) =>
                    event.dataTransfer.setData("text/plain", String(e.id))
                  }
                  onDragOver={(event) => event.preventDefault()}
                  onDrop={(event) => {
                    event.preventDefault();
                    const from = config.endpoints.findIndex(
                      (e) =>
                        e.id ===
                        Number(event.dataTransfer.getData("text/plain")),
                    );
                    if (from >= 0 && from !== index) {
                      const ids = config.endpoints.map((e) => e.id);
                      ids.splice(index, 0, ids.splice(from, 1)[0]);
                      action(() =>
                        api.reorderProviderChildren(
                          settings,
                          p.id,
                          "endpoints",
                          ids,
                        ),
                      );
                    }
                  }}
                >
                  <Typography variant="body2">
                    {t(index ? "备用地址" : "主地址")}
                  </Typography>
                  <Typography
                    variant="body2"
                    sx={{ flex: "1 1 180px", overflowWrap: "anywhere" }}
                  >
                    {e.base_url}
                  </Typography>
                  <Typography variant="caption">
                    {t(
                      !e.enabled
                        ? "停用"
                        : e.health?.available === false
                          ? "冷却中"
                          : "可用",
                    )}
                  </Typography>
                  {orderButtons("endpoints", index)}
                  <Button
                    variant="text"
                    size="small"
                    disabled={busy}
                    onClick={() =>
                      action(async () => {
                        const result = await api.testEndpointConnection(
                          settings,
                          e.id,
                        );
                        setTest((current) => ({
                          ...current,
                          [e.id]: result.ok
                            ? t("地址可达（未验证 Key）")
                            : (result.message ?? t("地址不可达")),
                        }));
                      })
                    }
                  >
                    {t("测试")}
                  </Button>
                  <Button
                    variant="text"
                    size="small"
                    onClick={() => choose(`endpoint:${e.id}`)}
                  >
                    {t("编辑")}
                  </Button>
                </Box>
                {test[e.id] ? (
                  <Typography variant="caption">{test[e.id]}</Typography>
                ) : null}
              </Box>
            ))}
          </>
        }
      </Box>
      {edit?.startsWith("endpoint:") ? (
        <ChildEditor
          key={edit}
          kind="endpoint"
          config={config}
          itemId={Number(edit.split(":")[1]) || null}
          settings={settings}
          busy={busy}
          run={run}
          onDirty={childChanged}
          onClose={() => choose(null)}
          onSaved={() => {
            childChanged(false);
            setEdit(null);
          }}
          onDelete={(label, operation) => setRemoval({ label, run: operation })}
        />
      ) : null}
      {p.provider_type === "openai_codex_oauth" ? (
        <CodexOAuthPanel
          settings={settings}
          item={config}
          onRefresh={async () => {
            await run(async () => {});
          }}
          onMessage={onMessage}
        />
      ) : (
        <>
          <Box component="section">
            <Box sx={{ ...row, justifyContent: "space-between", mb: 1 }}>
              <Box sx={{ ...row, gap: 1 }}>
                <Typography component="h3" variant="subtitle2">
                  {t("API Key")}
                </Typography>
                <Typography variant="caption" color="text.secondary">
                  {t("共 {{total}} 个 · {{available}} 可用", {
                    total: keySummary.total,
                    available: keySummary.available,
                  })}
                  {keySummary.cooldown > 0
                    ? ` · ${t("{{count}} 冷却", { count: keySummary.cooldown })}`
                    : ""}
                  {keySummary.disabled > 0
                    ? ` · ${t("{{count}} 停用", { count: keySummary.disabled })}`
                    : ""}
                </Typography>
              </Box>
              <Box sx={{ ...row, gap: 0.75 }}>
                <Button
                  variant="outlined"
                  size="small"
                  disabled={busy}
                  onClick={() => {
                    if (childDirty) {
                      setPending(null);
                      return;
                    }
                    setEdit(null);
                    setBatchImportOpen((open) => !open);
                  }}
                >
                  <PlaylistAddOutlined fontSize="small" sx={{ mr: 0.5 }} />
                  {t("批量导入")}
                </Button>
                <Button
                  variant="text"
                  size="small"
                  disabled={busy}
                  onClick={() => choose("key:new")}
                >
                  <Plus fontSize="small" sx={{ mr: 0.25 }} />
                  {t("添加 Key")}
                </Button>
                <Button
                  variant="text"
                  size="small"
                  disabled={
                    busy ||
                    batchTesting !== null ||
                    config.keys.every((k) => !k.enabled) ||
                    config.endpoints.length === 0
                  }
                  onClick={() => void probeAllEnabledKeys()}
                >
                  <NetworkCheckOutlined fontSize="small" sx={{ mr: 0.5 }} />
                  {batchTesting
                    ? t("测活中 {{done}}/{{total}}", batchTesting)
                    : t("全部测活")}
                </Button>
                {failedEnabledKeys.length > 0 ? (
                  <Button
                    variant="outlined"
                    size="small"
                    color="warning"
                    disabled={busy || batchTesting !== null}
                    onClick={disableFailedKeys}
                  >
                    <BlockOutlined fontSize="small" sx={{ mr: 0.5 }} />
                    {t("停用失效 Key ({{count}})", {
                      count: failedEnabledKeys.length,
                    })}
                  </Button>
                ) : null}
              </Box>
            </Box>
            <TextField
              size="small"
              select
              fullWidth={false}
              label={t("Key 使用方式")}
              value={p.key_selection_strategy}
              disabled={busy}
              helperText={t(keyStrategyHelperText(p.key_selection_strategy))}
              sx={{
                mb: 1.5,
                alignSelf: "flex-start",
                width: { xs: "100%", sm: "auto" },
                "& .MuiInputBase-root": { width: { xs: "100%", sm: 260 } },
              }}
              onChange={(e) =>
                action(() =>
                  api.updateProvider(settings, p.id, {
                    key_selection_strategy: e.target
                      .value as KeySelectionStrategy,
                  }),
                )
              }
            >
              <MenuItem value="round_robin">{t("按请求轮询（默认）")}</MenuItem>
              <MenuItem value="sticky_round_robin">
                {t("按会话轮询（同会话复用）")}
              </MenuItem>
              <MenuItem value="ordered">{t("主备顺序")}</MenuItem>
              {p.key_selection_strategy === "weighted" ? (
                <MenuItem value="weighted" disabled>
                  {t("加权分配（兼容旧配置）")}
                </MenuItem>
              ) : null}
            </TextField>
            {batchImportOpen ? (
              <BatchKeyImportPanel
                providerId={p.id}
                settings={settings}
                busy={busy}
                run={run}
                onClose={() => setBatchImportOpen(false)}
                onImported={(summary) => {
                  setBatchImportOpen(false);
                  onMessage(summary);
                }}
              />
            ) : null}
            {edit === "key:new" ? (
              <Box sx={{ mb: 1.5 }}>
                <ChildEditor
                  key={edit}
                  kind="key"
                  config={config}
                  itemId={null}
                  settings={settings}
                  busy={busy}
                  run={run}
                  onDirty={childChanged}
                  onClose={() => choose(null)}
                  onSaved={() => {
                    childChanged(false);
                    setEdit(null);
                  }}
                  onDelete={(label, operation) =>
                    setRemoval({ label, run: operation })
                  }
                />
              </Box>
            ) : null}
            {config.keys.length === 0 ? (
              <Paper
                variant="outlined"
                sx={{ p: 2, borderRadius: 1.5, textAlign: "center" }}
              >
                <Typography variant="body2" color="text.secondary">
                  {t("尚未配置 API Key，点击「批量导入」可一次粘贴多条 Key。")}
                </Typography>
              </Paper>
            ) : (
              <Paper variant="outlined" sx={{ borderRadius: 1.5 }}>
                <Stack divider={<Divider />}>
                  {config.keys.map((k, index) => {
                    const probe = keyTests[k.id];
                    const probeChip = probe ? keyProbeChipMeta(probe, t) : null;
                    const cooldown = keyCooldownSummary(k, t);
                    const isEditing = edit === `key:${k.id}`;
                    const usage = k.usage;
                    const usageText =
                      usage && usage.request_count > 0
                        ? t("成功 {{ok}} · 失败 {{failed}} · {{tokens}} tok", {
                            ok: usage.request_success,
                            failed: usage.request_failed,
                            tokens: formatCompactInteger(usage.total_tokens),
                          })
                        : t("尚无调用记录");
                    const statusLabel = !k.enabled
                      ? t("停用")
                      : k.routing_availability?.available === false
                        ? t("冷却 / 不可用")
                        : t("可用");
                    const statusColor = !k.enabled
                      ? "default"
                      : k.routing_availability?.available === false
                        ? "warning"
                        : "success";
                    return (
                      <Box key={k.id}>
                        <Box
                          sx={{
                            display: "flex",
                            alignItems: "center",
                            gap: 1,
                            px: 1.5,
                            py: 1,
                            flexWrap: "wrap",
                            opacity: k.enabled ? 1 : 0.72,
                          }}
                        >
                          <Tooltip title={t(k.enabled ? "点击停用" : "点击启用")}>
                            <Switch
                              size="small"
                              checked={k.enabled}
                              disabled={busy || Boolean(togglingKeyIds[k.id])}
                              slotProps={{
                                input: {
                                  role: "switch",
                                  "aria-label": t("启用 Key {{name}}", {
                                    name: k.name,
                                  }),
                                },
                              }}
                              onChange={(_, checked) =>
                                void toggleSingleKey(k, checked)
                              }
                            />
                          </Tooltip>
                          <Box sx={{ flex: "1 1 220px", minWidth: 0 }}>
                            <Box sx={{ ...row, gap: 0.75 }}>
                              <Typography
                                variant="body2"
                                sx={{
                                  fontWeight: 500,
                                  overflowWrap: "anywhere",
                                }}
                              >
                                {k.name}
                              </Typography>
                              {k.secret_masked ? (
                                <Chip
                                  size="small"
                                  variant="outlined"
                                  label={k.secret_masked}
                                  sx={{
                                    height: 20,
                                    borderRadius: "4px",
                                    fontFamily:
                                      "ui-monospace, SFMono-Regular, Consolas, monospace",
                                    fontSize: 11,
                                    "& .MuiChip-label": { px: 0.75 },
                                  }}
                                />
                              ) : null}
                              <Chip
                                size="small"
                                color={statusColor}
                                variant={k.enabled ? "outlined" : "filled"}
                                label={statusLabel}
                                sx={{
                                  height: 20,
                                  fontSize: 11,
                                  "& .MuiChip-label": { px: 0.75 },
                                }}
                              />
                              {probeChip ? (
                                <Chip
                                  size="small"
                                  color={probeChip.color}
                                  label={probeChip.label}
                                  sx={{
                                    height: 20,
                                    fontSize: 11,
                                    "& .MuiChip-label": { px: 0.75 },
                                  }}
                                />
                              ) : null}
                            </Box>
                            <Typography
                              variant="caption"
                              color="text.secondary"
                              sx={{
                                display: "block",
                                mt: 0.25,
                                overflowWrap: "anywhere",
                              }}
                            >
                              {usageText}
                              {cooldown ? ` · ${cooldown}` : ""}
                              {probe && !probe.ok && probe.message
                                ? ` · ${probe.message}`
                                : ""}
                            </Typography>
                          </Box>
                          <Box sx={{ ...row, gap: 0.25 }}>
                            {p.key_selection_strategy === "ordered"
                              ? orderButtons("keys", index)
                              : null}
                            <Button
                              variant="text"
                              size="small"
                              disabled={
                                busy ||
                                Boolean(testingKeyIds[k.id]) ||
                                config.endpoints.length === 0
                              }
                              onClick={() => void probeSingleKey(k)}
                            >
                              {testingKeyIds[k.id] ? t("测活中…") : t("测活")}
                            </Button>
                            <Button
                              variant="text"
                              size="small"
                              onClick={() =>
                                choose(isEditing ? null : `key:${k.id}`)
                              }
                            >
                              {t(isEditing ? "收起" : "编辑")}
                            </Button>
                            <Tooltip title={t("删除")}>
                              <IconButton
                                size="small"
                                color="error"
                                aria-label={t("删除 Key {{name}}", {
                                  name: k.name,
                                })}
                                disabled={busy}
                                onClick={() =>
                                  setRemoval({
                                    label: k.name,
                                    run: () =>
                                      api.deleteProviderKey(settings, k.id),
                                  })
                                }
                              >
                                <DeleteOutlined fontSize="small" />
                              </IconButton>
                            </Tooltip>
                          </Box>
                        </Box>
                        {isEditing ? (
                          <Box sx={{ px: 1.5, pb: 1.5 }}>
                            <ChildEditor
                              key={edit}
                              kind="key"
                              config={config}
                              itemId={k.id}
                              settings={settings}
                              busy={busy}
                              run={run}
                              onDirty={childChanged}
                              onClose={() => choose(null)}
                              onSaved={() => {
                                childChanged(false);
                                setEdit(null);
                              }}
                              onDelete={(label, operation) =>
                                setRemoval({ label, run: operation })
                              }
                            />
                          </Box>
                        ) : null}
                      </Box>
                    );
                  })}
                </Stack>
              </Paper>
            )}
          </Box>
        </>
      )}
      <Box component="section">
        <Box sx={{ ...row, justifyContent: "space-between", mb: 0.5 }}>
          <Typography component="h3" variant="subtitle2">
            {t("模型")}
          </Typography>
          {
            <Box sx={row}>
              <Button
                variant="text"
                disabled={busy}
                onClick={() => setSyncModelsOpen(true)}
              >
                {t("同步模型")}
              </Button>
              <Button
                variant="text"
                component={Link}
                to={`/models?provider_id=${p.id}`}
              >
                {t("管理模型 →")}
              </Button>
            </Box>
          }
        </Box>
        {
          <>
            <Typography variant="body2" color="text.secondary">
              {t("已发现")} {p.model_count ?? 0} {t("个模型")} ·{" "}
              {t("最近成功同步")}：
              {p.model_sync?.last_success_ms
                ? formatDateTime(p.model_sync.last_success_ms)
                : t("尚未同步")}
            </Typography>
            {p.model_sync?.error ? (
              <Alert severity="warning">
                {t("最近同步失败，保留上次成功库存。")}
              </Alert>
            ) : null}
          </>
        }
      </Box>
      <UpstreamModelProbePanel config={config} settings={settings} />
      <SyncUpstreamModelsDialog
        open={syncModelsOpen}
        providerId={p.id}
        providerName={p.name}
        settings={settings}
        onClose={() => setSyncModelsOpen(false)}
        onSynced={async () => {
          await run(async () => {});
          onMessage(t("模型列表已更新。"));
        }}
      />
      <Dialog
        open={pending !== undefined}
        onClose={busy ? undefined : () => setPending(undefined)}
        aria-label={t("放弃当前编辑的修改？")}
      >
        <DialogTitle>{t("放弃当前编辑的修改？")}</DialogTitle>
        <DialogContent></DialogContent>
        <DialogActions>
          <Button
            autoFocus
            variant="outlined"
            disabled={busy}
            onClick={() => setPending(undefined)}
          >
            {t("取消")}
          </Button>
          <Button
            color="error"
            loading={busy}
            onClick={() => {
              childChanged(false);
              setEdit(pending ?? null);
              setPending(undefined);
            }}
          >
            {t("放弃修改")}
          </Button>
        </DialogActions>
      </Dialog>
      <Dialog
        open={!!removal}
        onClose={busy ? undefined : () => setRemoval(null)}
        aria-label={t("确认删除 {{name}}？", { name: removal?.label ?? "" })}
      >
        <DialogTitle>
          {t("确认删除 {{name}}？", { name: removal?.label ?? "" })}
        </DialogTitle>
        <DialogContent></DialogContent>
        <DialogActions>
          <Button
            autoFocus
            variant="outlined"
            disabled={busy}
            onClick={() => setRemoval(null)}
          >
            {t("取消")}
          </Button>
          <Button
            color="error"
            loading={busy}
            onClick={() => {
              if (removal)
                void run(removal.run, "child")
                  .then(() => {
                    setRemoval(null);
                    childChanged(false);
                    setEdit(null);
                  })
                  .catch(() => {});
            }}
          >
            {t("确认删除")}
          </Button>
        </DialogActions>
      </Dialog>
    </Stack>
  );
}

function BatchKeyImportPanel(props: {
  providerId: number;
  settings: ConnectionSettings;
  busy: boolean;
  run: Run;
  onClose: () => void;
  onImported: (message: string) => void;
}) {
  const { t } = useI18n();
  const [text, setText] = useState("");
  const [prefix, setPrefix] = useState("Key");
  const [skipDuplicates, setSkipDuplicates] = useState(true);
  const parsed = parseBatchKeyInput(text);

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!parsed.items.length || props.busy) return;
    let summaryMessage = "";
    void props
      .run(async () => {
        const result = await api.batchCreateProviderKeys(
          props.settings,
          props.providerId,
          {
            items: parsed.items.map((item) => ({
              ...(item.name ? { name: item.name } : {}),
              secret: item.secret,
              enabled: true,
            })),
            name_prefix: prefix.trim() || "Key",
            skip_duplicates: skipDuplicates,
          },
        );
        const totalSkipped = result.skipped_duplicates + parsed.duplicateCount;
        summaryMessage =
          totalSkipped > 0
            ? t("已导入 {{created}} 个 Key，跳过 {{skipped}} 个重复 Key。", {
                created: result.created_count,
                skipped: totalSkipped,
              })
            : t("已导入 {{created}} 个 Key。", {
                created: result.created_count,
              });
      })
      .then(() => {
        props.onImported(summaryMessage);
      })
      .catch(() => {});
  };

  return (
    <Paper variant="outlined" sx={{ p: 2, mb: 1.5, borderRadius: 1.5 }}>
      <Stack component="form" spacing={1.5} onSubmit={submit}>
        <Typography variant="subtitle2">{t("批量导入 API Key")}</Typography>
        <TextField
          multiline
          minRows={4}
          maxRows={10}
          size="small"
          label={t("批量粘贴 API Key")}
          placeholder={t(
            "每行一个 Key，支持逗号分隔或「名称: sk-...」/「名称=sk-...」格式；# 开头的注释行会自动忽略",
          )}
          value={text}
          disabled={props.busy}
          autoComplete="off"
          slotProps={{ htmlInput: { spellCheck: false } }}
          onChange={(e) => setText(e.target.value)}
        />
        <Box sx={grid}>
          <TextField
            size="small"
            label={t("默认名称前缀")}
            value={prefix}
            disabled={props.busy}
            helperText={t("未指定名称的行将自动编号，如 Key 1、Key 2")}
            onChange={(e) => setPrefix(e.target.value)}
          />
          <FormControlLabel
            control={
              <Checkbox
                checked={skipDuplicates}
                disabled={props.busy}
                onChange={(_, checked) => setSkipDuplicates(checked)}
              />
            }
            label={t("自动跳过已存在的重复 Key")}
          />
        </Box>
        <Box sx={{ ...row, justifyContent: "space-between" }}>
          <Typography variant="caption" color="text.secondary">
            {parsed.items.length > 0
              ? parsed.duplicateCount > 0
                ? t("已识别 {{count}} 个 Key（输入内自动去重 {{dup}} 个）", {
                    count: parsed.items.length,
                    dup: parsed.duplicateCount,
                  })
                : t("已识别 {{count}} 个 Key", { count: parsed.items.length })
              : t("请粘贴至少一个 API Key")}
          </Typography>
          <Box sx={row}>
            <Button
              variant="text"
              size="small"
              disabled={props.busy}
              onClick={props.onClose}
            >
              {t("取消")}
            </Button>
            <Button
              variant="contained"
              size="small"
              type="submit"
              loading={props.busy}
              disabled={props.busy || parsed.items.length === 0}
            >
              {t("导入 {{count}} 个 Key", { count: parsed.items.length })}
            </Button>
          </Box>
        </Box>
      </Stack>
    </Paper>
  );
}

function ChildEditor(props: {
  kind: "endpoint" | "key";
  config: ProviderWorkspace;
  itemId: number | null;
  settings: ConnectionSettings;
  busy: boolean;
  run: Run;
  onDirty: (v: boolean) => void;
  onClose: () => void;
  onSaved: () => void;
  onDelete: (label: string, op: () => Promise<unknown>) => void;
}) {
  const { t } = useI18n();
  const endpoint = props.config.endpoints.find((e) => e.id === props.itemId);
  const key = props.config.keys.find((k) => k.id === props.itemId);
  const item = props.kind === "endpoint" ? endpoint : key;
  const [name, setName] = useState(item?.name ?? "");
  const [value, setValue] = useState(endpoint?.base_url ?? "");
  const [enabled, setEnabled] = useState(item?.enabled ?? true);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const common = { name, enabled };
    const order = {
      priority:
        props.config[props.kind === "endpoint" ? "endpoints" : "keys"].length *
        10,
      weight: 1,
    };
    void props
      .run(async () => {
        if (props.kind === "endpoint") {
          if (endpoint)
            await api.updateEndpoint(props.settings, endpoint.id, {
              ...common,
              base_url: value,
            });
          else
            await api.createEndpoint(props.settings, props.config.provider.id, {
              ...common,
              ...order,
              base_url: value,
            });
        } else {
          if (key)
            await api.updateProviderKey(props.settings, key.id, {
              ...common,
              ...(value ? { secret: value } : {}),
            });
          else
            await api.createProviderKey(
              props.settings,
              props.config.provider.id,
              { ...common, ...order, secret: value },
            );
        }
      }, "child")
      .then(props.onSaved)
      .catch(() => {});
  };
  return (
    <Box sx={{ p: 2, border: 1, borderColor: "divider", borderRadius: 1 }}>
      <Box
        component="form"
        onSubmit={submit}
        onChange={() => props.onDirty(true)}
        sx={grid}
      >
        <TextField
          size="small"
          label={t("名称")}
          required={props.kind === "endpoint" || Boolean(item)}
          placeholder={
            props.kind === "key" && !item
              ? t("留空自动命名为 Key N")
              : undefined
          }
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <TextField
          size="small"
          label={t(
            props.kind === "endpoint"
              ? "服务地址"
              : item
                ? "替换 API Key（留空保留）"
                : "API Key",
          )}
          required={props.kind === "endpoint" || !item}
          type={props.kind === "endpoint" ? "url" : "password"}
          autoComplete="off"
          helperText={
            props.kind === "key" && key?.secret_masked
              ? t("当前密钥：{{masked}}", { masked: key.secret_masked })
              : undefined
          }
          value={value}
          onChange={(e) => setValue(e.target.value)}
        />
        <FormControlLabel
          label={t("启用")}
          control={
            <Checkbox checked={enabled} onChange={(_, v) => setEnabled(v)} />
          }
        />
        <Box sx={row}>
          <Button
            loading={props.busy}
            variant="text"
            type="submit"
            disabled={props.busy}
          >
            {t("保存")}
          </Button>
          <Button variant="text" onClick={props.onClose}>
            {t("取消")}
          </Button>
          {item ? (
            <Button
              variant="text"
              color="error"
              disabled={props.busy}
              onClick={() =>
                props.onDelete(item.name, () =>
                  props.kind === "endpoint"
                    ? api.deleteEndpoint(props.settings, item.id)
                    : api.deleteProviderKey(props.settings, item.id),
                )
              }
            >
              {t("删除")}
            </Button>
          ) : null}
        </Box>
      </Box>
      {key && props.kind === "key" ? (
        <Accordion
          sx={{ mt: 1 }}
          slotProps={{ transition: { unmountOnExit: true } }}
        >
          <AccordionSummary expandIcon={<ChevronDown fontSize="small" />}>
            {t("高级：模型允许列表")}
          </AccordionSummary>
          <AccordionDetails>
            <UpstreamKeyModels
              settings={props.settings}
              keyId={key.id}
              onChanged={async () => {}}
            />
          </AccordionDetails>
        </Accordion>
      ) : null}
    </Box>
  );
}

function AdvancedEditor({
  config,
  settings,
  system,
  busy,
  run,
  mark,
}: EditorProps & { system: SystemConfigResponse | null }) {
  const { t } = useI18n();
  const p = config.provider;
  const [retries, setRetries] = useState(
    p.max_retries ?? Math.min((p.max_attempts ?? 2) - 1, 2),
  );
  const [timeout, setTimeout] = useState(
    p.request_timeout_ms?.toString() ?? "",
  );
  const [concurrency, setConcurrency] = useState(
    p.max_concurrency?.toString() ?? "",
  );
  const [failover, setFailover] = useState(p.endpoint_failover ?? true);
  const [proxyUrl, setProxyUrl] = useState(p.proxy_url ?? "");
  const [costMultiplier, setCostMultiplier] = useState(
    p.cost_multiplier ?? "",
  );
  const [ws, setWs] = useState(p.websocket_enabled);
  const [bridge, setBridge] = useState(
    p.beta_features.includes("responses-http-to-ws"),
  );
  const [usage, setUsage] = useState(p.supports_include_usage);
  const [rules, setRules] = useState(() =>
    createRequestOverridesDraft(p.request_overrides),
  );
  const [showRules, setShowRules] = useState(false);
  const [ruleError, setRuleError] = useState("");
  const submit = (
    e: FormEvent,
    section: string,
    payload: Parameters<typeof api.updateProvider>[2],
  ) => {
    e.preventDefault();
    void run(() => api.updateProvider(settings, p.id, payload), section).catch(
      () => {},
    );
  };
  return (
    <Stack spacing={2}>
      <Accordion>
        <AccordionSummary expandIcon={<ChevronDown fontSize="small" />}>
          {t("请求策略")}
        </AccordionSummary>
        <AccordionDetails>
          <Box
            component="form"
            onChange={() => mark("request", true)}
            onSubmit={(e) =>
              submit(e, "request", {
                max_retries: retries,
                request_timeout_ms: timeout ? Number(timeout) : null,
                max_concurrency: concurrency ? Number(concurrency) : null,
                endpoint_failover: failover,
                proxy_url: proxyUrl.trim() ? proxyUrl.trim() : null,
                cost_multiplier: costMultiplier.trim()
                  ? costMultiplier.trim()
                  : null,
              })
            }
            sx={{ ...grid }}
          >
            <TextField
              size="small"
              label={t("最大重试次数")}
              type="number"
              value={retries}
              slotProps={{ htmlInput: { min: 0, max: 2, step: 1 } }}
              onChange={(e) => setRetries(Number(e.target.value))}
            />
            <TextField
              size="small"
              label={t("请求超时（毫秒）")}
              type="number"
              value={timeout}
              placeholder={String(
                system?.stability?.upstream_request_timeout_ms ?? "",
              )}
              helperText={t("留空继承全局配置")}
              slotProps={{ htmlInput: { min: 1, max: 3600000, step: 1 } }}
              onChange={(e) => setTimeout(e.target.value)}
            />
            <TextField
              size="small"
              label={t("最大并发")}
              type="number"
              value={concurrency}
              helperText={t("留空不限制")}
              slotProps={{ htmlInput: { min: 1, max: 100000, step: 1 } }}
              onChange={(e) => setConcurrency(e.target.value)}
            />
            <FormControlLabel
              label={t("地址故障自动切换")}
              control={
                <Checkbox
                  checked={failover}
                  onChange={(_, v) => setFailover(v)}
                />
              }
            />
            <TextField
              size="small"
              label={t("出站代理（可选）")}
              value={proxyUrl}
              placeholder="http://127.0.0.1:7890 / socks5h://... / direct"
              helperText={t("留空继承全局代理；填 direct 强制直连；密码保存后自动脱敏")}
              onChange={(e) => setProxyUrl(e.target.value)}
            />
            <TextField
              size="small"
              label={t("计费倍率")}
              value={costMultiplier}
              placeholder="1"
              helperText={t("中转折扣或加价倍率（如 0.5 或 1.5），留空为 1x")}
              onChange={(e) => setCostMultiplier(e.target.value)}
            />
            <Typography
              variant="body2"
              color="text.secondary"
              sx={{ gridColumn: "1 / -1" }}
            >
              {t(
                "总尝试数为重试次数加一。全请求最多发送 3 次，包含跨上游切换和 OAuth 认证重放。",
              )}
            </Typography>
            <Button
              variant="text"
              disabled={busy}
              onClick={() => {
                setRetries(
                  p.max_retries ?? Math.min((p.max_attempts ?? 2) - 1, 2),
                );
                setTimeout(p.request_timeout_ms?.toString() ?? "");
                setConcurrency(p.max_concurrency?.toString() ?? "");
                setFailover(p.endpoint_failover ?? true);
                setProxyUrl(p.proxy_url ?? "");
                setCostMultiplier(p.cost_multiplier ?? "");
                mark("request", false);
              }}
            >
              {t("取消")}
            </Button>
            <Button
              loading={Boolean(busy)}
              variant="text"
              type="submit"
              disabled={busy}
            >
              {t("保存请求策略")}
            </Button>
          </Box>
        </AccordionDetails>
      </Accordion>
      <Accordion>
        <AccordionSummary expandIcon={<ChevronDown fontSize="small" />}>
          {t("协议兼容")}
        </AccordionSummary>
        <AccordionDetails>
          <Stack
            component="form"
            onChange={() => mark("protocol", true)}
            onSubmit={(e) =>
              submit(e, "protocol", {
                supports_include_usage: usage,
                websocket_enabled: ws,
                beta_features: bridge ? ["responses-http-to-ws"] : [],
              })
            }
            spacing={1}
          >
            <FormControlLabel
              label={t("补充 Usage 信息（Chat Completions 流式请求）")}
              control={
                <Checkbox checked={usage} onChange={(_, v) => setUsage(v)} />
              }
            />
            {system?.capabilities?.websocket ? (
              <FormControlLabel
                label={t("启用 WebSocket 传输")}
                control={
                  <Checkbox checked={ws} onChange={(_, v) => setWs(v)} />
                }
              />
            ) : null}
            {system?.capabilities?.websocket_to_http ? (
              <FormControlLabel
                label={t("允许 WebSocket 请求回退到 HTTP 上游")}
                control={
                  <Checkbox
                    checked={bridge}
                    onChange={(_, v) => setBridge(v)}
                  />
                }
              />
            ) : null}
            <Button
              variant="text"
              disabled={busy}
              onClick={() => {
                setUsage(p.supports_include_usage);
                setWs(p.websocket_enabled);
                setBridge(p.beta_features.includes("responses-http-to-ws"));
                mark("protocol", false);
              }}
            >
              {t("取消")}
            </Button>
            <Button
              loading={Boolean(busy)}
              variant="text"
              type="submit"
              disabled={busy}
            >
              {t("保存协议兼容")}
            </Button>
          </Stack>
        </AccordionDetails>
      </Accordion>
      {system?.capabilities?.request_rewrite ? (
        <Accordion>
          <AccordionSummary expandIcon={<ChevronDown fontSize="small" />}>
            {t("请求覆写")} ·{" "}
            {p.request_overrides.headers.length +
              p.request_overrides.body.length}{" "}
            {t("条规则")}
          </AccordionSummary>
          <AccordionDetails>
            {!showRules ? (
              <Button variant="text" onClick={() => setShowRules(true)}>
                {t("配置")}
              </Button>
            ) : (
              <Stack spacing={2}>
                <Suspense fallback={<CircularProgress size={24} />}>
                  <RulesEditor
                    value={rules}
                    disabled={busy}
                    onChange={(v) => {
                      setRules(v);
                      mark("rules", true);
                    }}
                  />
                </Suspense>
                {ruleError ? <Alert severity="error">{ruleError}</Alert> : null}
                <Button
                  variant="text"
                  disabled={busy}
                  onClick={() => {
                    setRules(createRequestOverridesDraft(p.request_overrides));
                    setRuleError("");
                    mark("rules", false);
                    setShowRules(false);
                  }}
                >
                  {t("取消")}
                </Button>
                <Button
                  variant="text"
                  disabled={busy}
                  onClick={() => {
                    const result = parseRequestOverridesDraft(rules);
                    if (!result.ok) {
                      setRuleError(result.error);
                      return;
                    }
                    setRuleError("");
                    void run(
                      () =>
                        api.updateProvider(settings, p.id, {
                          request_overrides: result.value,
                        }),
                      "rules",
                    ).catch(() => {});
                  }}
                >
                  {t("保存请求覆写")}
                </Button>
              </Stack>
            )}
          </AccordionDetails>
        </Accordion>
      ) : null}
    </Stack>
  );
}

function RuntimePanel({
  settings,
  id,
}: {
  settings: ConnectionSettings;
  id: number;
}) {
  const { t } = useI18n();
  const [data, setData] = useState<UpstreamRuntimeState | null>(null);
  const [error, setError] = useState("");
  const [version, setVersion] = useState(0);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const value = await api.loadUpstreamRuntime(settings, id);
        if (!cancelled) {
          setData(value);
          setError("");
        }
      } catch (e) {
        if (!cancelled) setError(String(e));
      } finally {
        if (!cancelled) timer = setTimeout(() => void refresh(), 10000);
      }
    };
    void refresh();
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [settings, id, version]);
  return (
    <Stack spacing={2}>
      <Box sx={row}>
        <Button variant="text" onClick={() => setVersion((v) => v + 1)}>
          {t("刷新状态")}
        </Button>
        <Button
          variant="text"
          disabled={busy}
          onClick={() => {
            setBusy(true);
            void api
              .resetProviderCircuit(settings, id)
              .then(() => setVersion((v) => v + 1))
              .catch((e) => setError(String(e)))
              .finally(() => setBusy(false));
          }}
        >
          {t("重置故障状态")}
        </Button>
        <Button variant="text" component={Link} to={`/logs?provider_id=${id}`}>
          {t("请求日志 →")}
        </Button>
      </Box>
      <Typography variant="caption" color="text.secondary">
        {t("每 10 秒刷新。重置连接故障时保留上游要求的限流等待。")}
      </Typography>
      {error ? <Alert severity="error">{error}</Alert> : null}
      {!data && !error ? <CircularProgress size={24} /> : null}
      {data ? (
        <>
          <Typography>
            {t("并发")} {data.provider.runtime?.in_flight ?? 0} /{" "}
            {data.provider.runtime?.max_concurrency ?? "∞"} · EWMA{" "}
            {formatMs(data.provider.runtime?.latency_ewma_ms ?? 0)} ·{" "}
            {t("亲和会话")} {data.provider.affinity_sessions ?? 0}
          </Typography>
          <Box component="section">
            <Box sx={{ ...row, justifyContent: "space-between", mb: 0.5 }}>
              <Typography component="h3" variant="subtitle2">
                {t("地址 / Key 健康")}
              </Typography>
              {undefined}
            </Box>
            {
              <>
                {[...data.endpoints, ...data.keys].map((item) => (
                  <Box
                    key={`${"base_url" in item ? "endpoint" : "key"}:${item.id}`}
                    sx={{ py: 1, borderBottom: 1, borderColor: "divider" }}
                  >
                    <Typography variant="body2">
                      {item.name} ·{" "}
                      {t(
                        !item.enabled
                          ? "停用"
                          : item.health?.available === false
                            ? "冷却中"
                            : "可用",
                      )}
                    </Typography>
                    <Typography
                      variant="caption"
                      sx={{ overflowWrap: "anywhere" }}
                    >
                      {"routing_availability" in item
                        ? item.routing_availability?.reason
                        : ""}{" "}
                      {item.health?.last_error_message}{" "}
                      {item.health?.open_until_ms
                        ? formatDateTime(item.health.open_until_ms)
                        : ""}
                      {"quota" in item && item.quota?.cooldown_until_ms
                        ? ` · ${t("配额等待至")} ${formatDateTime(item.quota.cooldown_until_ms)}`
                        : ""}
                    </Typography>
                  </Box>
                ))}
              </>
            }
          </Box>
          <Box component="section">
            <Box sx={{ ...row, justifyContent: "space-between", mb: 0.5 }}>
              <Typography component="h3" variant="subtitle2">
                {t("最近错误")}
              </Typography>
              {undefined}
            </Box>
            {
              <>
                <Typography variant="caption" color="text.secondary">
                  {t("最多 50 条，重启后清空；长期追溯请查看请求日志。")}
                </Typography>
                {data.recent_errors.length ? (
                  data.recent_errors.map((e, i) => (
                    <Box
                      key={`${e.time_ms}:${i}`}
                      sx={{ py: 1, borderBottom: 1, borderColor: "divider" }}
                    >
                      <Typography variant="body2">
                        {formatDateTime(e.time_ms)} · {e.category} ·{" "}
                        {e.status ?? "—"}
                      </Typography>
                      <Typography variant="caption">
                        {t("地址")} #{e.endpoint_id} · Key #{e.key_id} ·{" "}
                        {e.summary}
                      </Typography>
                    </Box>
                  ))
                ) : (
                  <Typography variant="body2">{t("暂无错误")}</Typography>
                )}
              </>
            }
          </Box>
        </>
      ) : null}
    </Stack>
  );
}

function UnsavedNavigationGuard({
  shouldBlock,
  busy,
  id,
  showConfirmation,
}: {
  shouldBlock: () => boolean;
  busy: boolean;
  id: number;
  showConfirmation: boolean;
}) {
  const { t } = useI18n();
  const blocker = useBlocker(
    ({ nextLocation }) =>
      shouldBlock() &&
      (nextLocation.pathname !== "/upstreams" ||
        Number(new URLSearchParams(nextLocation.search).get("provider_id")) !==
          id),
  );
  return (
    <Dialog
      open={showConfirmation && blocker.state === "blocked"}
      onClose={
        busy ? undefined : () => blocker.state === "blocked" && blocker.reset()
      }
      aria-label={t("放弃未保存的修改？")}
    >
      <DialogTitle>{t("放弃未保存的修改？")}</DialogTitle>
      <DialogContent></DialogContent>
      <DialogActions>
        <Button
          autoFocus
          variant="outlined"
          disabled={busy}
          onClick={() => blocker.state === "blocked" && blocker.reset()}
        >
          {t("取消")}
        </Button>
        <Button
          color="error"
          loading={busy}
          onClick={() => blocker.state === "blocked" && blocker.proceed()}
        >
          {t("放弃修改")}
        </Button>
      </DialogActions>
    </Dialog>
  );
}

function UpstreamModelProbePanel({
  config,
  settings,
}: {
  config: ProviderWorkspace;
  settings: ConnectionSettings;
}) {
  const { t } = useI18n();
  const p = config.provider;
  const [expanded, setExpanded] = useState(false);
  const [models, setModels] = useState<ProviderModel[]>([]);
  const [endpointId, setEndpointId] = useState<string>("");
  const [keyId, setKeyId] = useState<string>("");
  const [model, setModel] = useState("");
  const [prompt, setPrompt] = useState("Reply with OK.");
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<UpstreamModelTestResult | null>(null);
  const [err, setErr] = useState("");

  useEffect(() => {
    if (!expanded) return;
    let cancelled = false;
    void api
      .loadProviderModels(settings, p.id)
      .then((list) => {
        if (cancelled) return;
        setModels(list.filter((m) => m.enabled && m.available));
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [expanded, p.id, settings]);

  const runProbe = async (event: FormEvent) => {
    event.preventDefault();
    if (testing) return;
    setTesting(true);
    setErr("");
    try {
      const res = await api.testUpstreamModel(settings, p.id, {
        ...(endpointId ? { endpoint_id: Number(endpointId) } : {}),
        ...(keyId ? { key_id: Number(keyId) } : {}),
        ...(model.trim() ? { model: model.trim() } : {}),
        ...(prompt.trim() ? { prompt: prompt.trim() } : {}),
      });
      setResult(res);
    } catch (error) {
      setResult(null);
      setErr(error instanceof Error ? error.message : String(error));
    } finally {
      setTesting(false);
    }
  };

  return (
    <Accordion
      expanded={expanded}
      onChange={(_, next) => setExpanded(next)}
      variant="outlined"
      disableGutters
      sx={{ borderRadius: 1.5, "&:before": { display: "none" } }}
    >
      <AccordionSummary expandIcon={<ChevronDown fontSize="small" />}>
        <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
          <PlayArrowOutlined fontSize="small" color="primary" />
          <Typography variant="subtitle2">{t("真实模型对话测试")}</Typography>
        </Stack>
      </AccordionSummary>
      <AccordionDetails>
        <Stack component="form" spacing={1.5} onSubmit={(e) => void runProbe(e)}>
          <Typography variant="body2" color="text.secondary">
            {t(
              "按当前上游协议、请求覆写与代理设置发起一次最小真实对话请求，验证端到端连通性并测量首包与总延迟。",
            )}
          </Typography>
          <Box sx={grid}>
            <TextField
              select
              size="small"
              label={t("测试地址")}
              value={endpointId}
              disabled={testing}
              onChange={(e) => setEndpointId(e.target.value)}
            >
              <MenuItem value="">{t("自动选择首个可用地址")}</MenuItem>
              {config.endpoints.map((ep) => (
                <MenuItem key={ep.id} value={String(ep.id)}>
                  {ep.name} ({ep.base_url})
                </MenuItem>
              ))}
            </TextField>
            <TextField
              select
              size="small"
              label={t("测试凭据")}
              value={keyId}
              disabled={testing}
              onChange={(e) => setKeyId(e.target.value)}
            >
              <MenuItem value="">{t("自动选择首个可用凭据")}</MenuItem>
              {config.keys.map((k) => (
                <MenuItem key={k.id} value={String(k.id)}>
                  {k.name}
                </MenuItem>
              ))}
            </TextField>
            <TextField
              size="small"
              label={t("测试模型")}
              placeholder={
                models[0]?.upstream_model ?? t("留空自动选择首个已同步模型")
              }
              value={model}
              disabled={testing}
              onChange={(e) => setModel(e.target.value)}
            />
            <TextField
              size="small"
              label={t("测试提示词")}
              value={prompt}
              disabled={testing}
              onChange={(e) => setPrompt(e.target.value)}
            />
          </Box>
          {models.length > 0 ? (
            <Stack
              direction="row"
              useFlexGap
              spacing={0.5}
              sx={{ flexWrap: "wrap" }}
            >
              {models.slice(0, 8).map((item) => (
                <Chip
                  key={item.id}
                  size="small"
                  variant={model === item.upstream_model ? "filled" : "outlined"}
                  color={model === item.upstream_model ? "primary" : "default"}
                  label={item.upstream_model}
                  onClick={() => setModel(item.upstream_model)}
                />
              ))}
            </Stack>
          ) : null}
          <Box sx={{ display: "flex", justifyContent: "flex-end" }}>
            <Button
              type="submit"
              variant="contained"
              size="small"
              startIcon={<PlayArrowOutlined fontSize="small" />}
              loading={testing}
              disabled={
                testing ||
                config.endpoints.length === 0 ||
                config.keys.length === 0
              }
            >
              {t("发送测试请求")}
            </Button>
          </Box>
          {err ? <Alert severity="error">{err}</Alert> : null}
          {result ? (
            <Alert severity={result.ok ? "success" : "error"}>
              <Stack spacing={0.5}>
                <Stack
                  direction="row"
                  useFlexGap
                  spacing={1}
                  sx={{ alignItems: "center", flexWrap: "wrap" }}
                >
                  <Typography variant="body2" sx={{ fontWeight: 600 }}>
                    {result.ok
                      ? t("测试通过 (HTTP {{status}})", {
                          status: result.status ?? 200,
                        })
                      : t("测试失败{{status}}", {
                          status: result.status ? ` (HTTP ${result.status})` : "",
                        })}
                  </Typography>
                  <Chip size="small" label={result.model} />
                  {result.ttft_ms !== null ? (
                    <Typography
                      variant="caption"
                      sx={{ fontVariantNumeric: "tabular-nums" }}
                    >
                      TTFT {formatMs(result.ttft_ms)}
                    </Typography>
                  ) : null}
                  <Typography
                    variant="caption"
                    sx={{ fontVariantNumeric: "tabular-nums" }}
                  >
                    {t("总耗时")} {formatMs(result.total_ms)}
                  </Typography>
                </Stack>
                <Typography variant="caption" color="text.secondary">
                  {result.endpoint_name} · {result.key_name}
                </Typography>
                {result.preview ? (
                  <Typography
                    variant="body2"
                    sx={{
                      fontFamily:
                        "ui-monospace, SFMono-Regular, Consolas, monospace",
                      whiteSpace: "pre-wrap",
                      overflowWrap: "anywhere",
                    }}
                  >
                    {result.preview}
                  </Typography>
                ) : null}
                {result.error ? (
                  <Typography
                    variant="body2"
                    sx={{ overflowWrap: "anywhere" }}
                  >
                    {result.error}
                  </Typography>
                ) : null}
              </Stack>
            </Alert>
          ) : null}
        </Stack>
      </AccordionDetails>
    </Accordion>
  );
}
