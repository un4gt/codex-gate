import {
  CACHE_HIT_RATE_HELP,
  cacheHitRate,
  formatCacheHitRate,
  formatOutputRate,
  formatTtft,
  isEstimatedTtft,
  ttftHelp,
  OUTPUT_RATE_HELP,
} from "@/lib/logMetrics";
import ChevronRight from "@mui/icons-material/ChevronRightOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import Copy from "@mui/icons-material/ContentCopyOutlined";
import DownloadOutlined from "@mui/icons-material/DownloadOutlined";
import HelpOutlineOutlined from "@mui/icons-material/HelpOutlineOutlined";
import {
default as ChevronDown,
default as ExpandMoreOutlined,
} from "@mui/icons-material/ExpandMoreOutlined";
import Search from "@mui/icons-material/SearchOutlined";
import Columns3 from "@mui/icons-material/ViewColumnOutlined";
import Accordion from "@mui/material/Accordion";
import AccordionDetails from "@mui/material/AccordionDetails";
import AccordionSummary from "@mui/material/AccordionSummary";
import Alert from "@mui/material/Alert";
import Chip from "@mui/material/Chip";
import Drawer from "@mui/material/Drawer";
import IconButton from "@mui/material/IconButton";
import LinearProgress from "@mui/material/LinearProgress";
import Stack from "@mui/material/Stack";
import TablePagination from "@mui/material/TablePagination";
import Tooltip from "@mui/material/Tooltip";
import { useEffect,useMemo,useRef,useState } from "react";
import { useSearchParams } from "react-router";

import { t,useI18n } from "@/lib/i18n";
import { TableSkeleton } from "@/components/console/TableSkeleton";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import Checkbox from "@mui/material/Checkbox";
import Divider from "@mui/material/Divider";
import ListItemText from "@mui/material/ListItemText";
import Menu from "@mui/material/Menu";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Select from "@mui/material/Select";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import Typography from "@mui/material/Typography";
import {
loadConsolePreferences,
loadLogEndpoints,
loadRequestLogs,
updateConsolePreferences,
} from "../lib/api";
import {
formatCompactInteger,
formatDateTime,
formatModelName,
formatMs,
formatRequestPath,
formatRequestType,
REQUEST_TYPE_OPTIONS,
} from "../lib/format";
import {
calculateRequestPricing,
describeUnpricedReason,
formatUsd,
} from "../lib/pricing";
import Decimal from "decimal.js-light";
import type {
ApiKeyWorkspace,
ConnectionSettings,
ProviderWorkspace,
RequestLogRow,
} from "../lib/types";
import { useRemoteResource } from "@/lib/useRemoteResource";
interface LogsPageProps {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  apiKeys: ApiKeyWorkspace[];
  refreshKey: number;
  onMessage: (message: string) => void;
}
export type LogStatusFilterValue =
  | ""
  | "anomaly"
  | "2xx_anomaly"
  | "4"
  | "5"
  | "2";

interface LogFilters {
  query: string;
  statusClass: LogStatusFilterValue;
  apiKeyId: string;
  model: string;
  apiFormat: "" | "chat_completions" | "responses" | "messages" | "gemini";
  providerId: string;
  endpointId: string;
  durationMin: string;
  durationMax: string;
  tokenMin: string;
  tokenMax: string;
  usageObserved: "" | "true" | "false";
  reasoningMin: string;
  reasoningMax: string;
  timeFrom: string;
  timeTo: string;
  timeFromMs?: number;
  timeToMs?: number;
}
const EMPTY_FILTERS: LogFilters = {
  query: "",
  statusClass: "",
  apiKeyId: "",
  model: "",
  apiFormat: "",
  providerId: "",
  endpointId: "",
  durationMin: "",
  durationMax: "",
  tokenMin: "",
  tokenMax: "",
  usageObserved: "",
  reasoningMin: "",
  reasoningMax: "",
  timeFrom: "",
  timeTo: "",
  timeFromMs: undefined,
  timeToMs: undefined,
};

function msToDatetimeLocal(ms: number): string {
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

function datetimeLocalToMs(value: string): number | undefined {
  if (!value.trim()) return undefined;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : undefined;
}

export interface LogFilterValidation {
  timeFromError: string | null;
  timeToError: string | null;
  durationMinError: string | null;
  durationMaxError: string | null;
  tokenMinError: string | null;
  tokenMaxError: string | null;
  reasoningMinError: string | null;
  reasoningMaxError: string | null;
  hasError: boolean;
}

function parseNonNegativeIntField(raw: string): {
  value: number | undefined;
  error: string | null;
} {
  const trimmed = raw.trim();
  if (!trimmed) return { value: undefined, error: null };
  if (!/^\d+$/.test(trimmed)) {
    return { value: undefined, error: t("请输入非负整数") };
  }
  const num = Number(trimmed);
  if (!Number.isSafeInteger(num)) {
    return { value: undefined, error: t("请输入非负整数") };
  }
  return { value: num, error: null };
}

function validateNonNegativeIntRange(
  minRaw: string,
  maxRaw: string,
): { minError: string | null; maxError: string | null } {
  const minParsed = parseNonNegativeIntField(minRaw);
  const maxParsed = parseNonNegativeIntField(maxRaw);
  if (minParsed.error || maxParsed.error) {
    return { minError: minParsed.error, maxError: maxParsed.error };
  }
  if (
    minParsed.value !== undefined &&
    maxParsed.value !== undefined &&
    minParsed.value > maxParsed.value
  ) {
    return { minError: null, maxError: t("上限不能小于下限") };
  }
  return { minError: null, maxError: null };
}

export function validateLogFilters(
  filters: Pick<
    LogFilters,
    | "timeFrom"
    | "timeTo"
    | "timeFromMs"
    | "timeToMs"
    | "durationMin"
    | "durationMax"
    | "tokenMin"
    | "tokenMax"
    | "reasoningMin"
    | "reasoningMax"
  >,
): LogFilterValidation {
  const fromTrimmed = filters.timeFrom.trim();
  const toTrimmed = filters.timeTo.trim();
  const fromMs = filters.timeFromMs ?? datetimeLocalToMs(fromTrimmed);
  const toMs = filters.timeToMs ?? datetimeLocalToMs(toTrimmed);
  let timeFromError: string | null = null;
  let timeToError: string | null = null;
  if (fromTrimmed && fromMs === undefined) {
    timeFromError = t("请输入有效的时间");
  }
  if (toTrimmed && toMs === undefined) {
    timeToError = t("请输入有效的时间");
  }
  if (
    !timeFromError &&
    !timeToError &&
    fromMs !== undefined &&
    toMs !== undefined &&
    fromMs > toMs
  ) {
    timeToError = t("结束时间不能早于开始时间");
  }

  const duration = validateNonNegativeIntRange(
    filters.durationMin,
    filters.durationMax,
  );
  const tokens = validateNonNegativeIntRange(
    filters.tokenMin,
    filters.tokenMax,
  );
  const reasoning = validateNonNegativeIntRange(
    filters.reasoningMin,
    filters.reasoningMax,
  );

  const hasError = Boolean(
    timeFromError ||
      timeToError ||
      duration.minError ||
      duration.maxError ||
      tokens.minError ||
      tokens.maxError ||
      reasoning.minError ||
      reasoning.maxError,
  );

  return {
    timeFromError,
    timeToError,
    durationMinError: duration.minError,
    durationMaxError: duration.maxError,
    tokenMinError: tokens.minError,
    tokenMaxError: tokens.maxError,
    reasoningMinError: reasoning.minError,
    reasoningMaxError: reasoning.maxError,
    hasError,
  };
}

export function logFiltersFromSearch(search: string): LogFilters {
  const params = new URLSearchParams(search);
  const id = (key: string) => {
    const value = params.get(key) ?? "";
    return /^\d+$/.test(value) && Number.isSafeInteger(Number(value)) && Number(value) > 0
      ? String(Number(value)) : "";
  };
  const parseTsMs = (key: string): number | undefined => {
    const raw = params.get(key) ?? "";
    if (!/^\d+$/.test(raw)) return undefined;
    const n = Number(raw);
    return Number.isSafeInteger(n) && n > 0 ? n : undefined;
  };
  const parseStatus = (): LogStatusFilterValue => {
    const statusFilter = params.get("status_filter") ?? "";
    if (statusFilter === "anomaly" || statusFilter === "2xx_anomaly") {
      return statusFilter;
    }
    const statusClass = params.get("status_class") ?? "";
    if (statusClass === "2" || statusClass === "4" || statusClass === "5") {
      return statusClass;
    }
    return "";
  };
  const timeFromMs = parseTsMs("time_from_ms");
  const timeToMs = parseTsMs("time_to_ms");
  return {
    ...EMPTY_FILTERS,
    statusClass: parseStatus(),
    providerId: id("provider_id"),
    endpointId: id("endpoint_id"),
    apiKeyId: id("api_key_id"),
    model: params.get("model") ?? "",
    timeFrom: timeFromMs !== undefined ? msToDatetimeLocal(timeFromMs) : "",
    timeTo: timeToMs !== undefined ? msToDatetimeLocal(timeToMs) : "",
    timeFromMs,
    timeToMs,
  };
}
export const LOG_COLUMN_DEFINITIONS = [
  {
    id: "time",
    label: "时间",
    defaultWidth: 160,
    minWidth: 112,
    maxWidth: 320,
  },
  {
    id: "service_tier",
    label: "服务档位",
    defaultWidth: 140,
    minWidth: 100,
    maxWidth: 280,
  },
  {
    id: "model",
    label: "模型",
    defaultWidth: 180,
    minWidth: 120,
    maxWidth: 480,
  },
  {
    id: "request_path",
    label: "请求路径 / 转换",
    defaultWidth: 240,
    minWidth: 160,
    maxWidth: 480,
  },
  {
    id: "status",
    label: "状态",
    defaultWidth: 88,
    minWidth: 72,
    maxWidth: 180,
  },
  {
    id: "duration",
    label: "耗时",
    defaultWidth: 110,
    minWidth: 80,
    maxWidth: 240,
  },
  {
    id: "total_tokens",
    label: "用量",
    defaultWidth: 200,
    minWidth: 160,
    maxWidth: 640,
  },
  {
    id: "api_key",
    label: "密钥",
    defaultWidth: 130,
    minWidth: 96,
    maxWidth: 360,
  },
  {
    id: "provider",
    label: "上游",
    defaultWidth: 140,
    minWidth: 96,
    maxWidth: 360,
  },
  {
    id: "endpoint",
    label: "目标",
    defaultWidth: 140,
    minWidth: 96,
    maxWidth: 360,
  },
  {
    id: "transport",
    label: "传输",
    defaultWidth: 110,
    minWidth: 88,
    maxWidth: 240,
  },
  {
    id: "first_byte",
    label: "首字节",
    defaultWidth: 100,
    minWidth: 80,
    maxWidth: 240,
  },
  { id: "output_rate", label: "平均输出速度", defaultWidth: 130, minWidth: 100, maxWidth: 240 },
  { id: "reasoning_effort", label: "思考级别", defaultWidth: 130, minWidth: 100, maxWidth: 240 },
  { id: "ttft", label: "TTFT", defaultWidth: 100, minWidth: 80, maxWidth: 240 },
  { id: "cost", label: "成本", defaultWidth: 110, minWidth: 88, maxWidth: 240 },
  {
    id: "request_id",
    label: "请求 ID",
    defaultWidth: 190,
    minWidth: 140,
    maxWidth: 480,
  },
  {
    id: "error_type",
    label: "错误类型",
    defaultWidth: 150,
    minWidth: 112,
    maxWidth: 420,
  },
] as const;
export type LogColumnId = (typeof LOG_COLUMN_DEFINITIONS)[number]["id"];
const LOG_COLUMN_DEFINITION_MAP = new Map(
  LOG_COLUMN_DEFINITIONS.map((column) => [column.id, column]),
);
const LEGACY_LOG_USAGE_COLUMN_IDS = new Set([
  "input_tokens",
  "output_tokens",
  "cache_read",
  "cache_write",
  "reasoning",
]);
export const DEFAULT_LOG_COLUMNS: LogColumnId[] = [
  "time",
  "model",
  "status",
  "duration",
  "total_tokens",
  "cost",
  "api_key",
];
const LOG_COLUMN_IDS = new Set<LogColumnId>(
  LOG_COLUMN_DEFINITIONS.map((column) => column.id),
);

export function sanitizeLogColumns(columns: string[]): LogColumnId[] {
  const seen = new Set<LogColumnId>();
  const filtered: LogColumnId[] = [];
  for (const column of columns) {
    const normalized = LEGACY_LOG_USAGE_COLUMN_IDS.has(column)
      ? "total_tokens"
      : column;
    if (
      !LOG_COLUMN_IDS.has(normalized as LogColumnId) ||
      seen.has(normalized as LogColumnId)
    )
      continue;
    seen.add(normalized as LogColumnId);
    filtered.push(normalized as LogColumnId);
  }
  return filtered.length > 0 ? filtered : [...DEFAULT_LOG_COLUMNS];
}

export function formatUpstreamEndpoint(
  apiFormat: RequestLogRow["upstream_api_format"],
): string {
  return apiFormat ? formatRequestType(apiFormat) : "—";
}
export function formatRoutingProtocol(
  apiFormat: string | null | undefined,
  conversionMode: string | null | undefined,
): string {
  const endpoint = formatRequestType(apiFormat);
  if (conversionMode === "responses_via_chat")
    return `${endpoint} · Responses → Chat`;
  if (conversionMode === "messages_via_chat")
    return `${endpoint} · Chat → Messages`;
  return endpoint;
}
function totalTokens(row: RequestLogRow) {
  return (
    row.input_tokens +
    row.output_tokens +
    row.cache_read_input_tokens +
    row.cache_creation_input_tokens
  );
}
function visibleOutputTokens(row: RequestLogRow) {
  return Math.max(row.output_tokens - row.reasoning_output_tokens, 0);
}
export interface LogRowStatusDisplay {
  tone: "normal" | "warning" | "error";
  label: string;
  tooltip: string | null;
}

export function isAnomalyLogRow(
  row: Pick<RequestLogRow, "http_status" | "error_type">,
): boolean {
  return (row.http_status ?? 0) >= 400 || Boolean(row.error_type?.trim());
}

function formatLogErrorTooltip(
  row: Pick<RequestLogRow, "http_status" | "error_type" | "error_message">,
): string | null {
  const errorType = row.error_type?.trim() || "";
  const errorMessage = row.error_message?.trim() || "";
  if (!errorType && !errorMessage) return null;
  const statusPrefix =
    row.http_status != null ? `HTTP ${row.http_status} · ` : "";
  if (errorType && errorMessage) {
    return `${statusPrefix}${errorType}: ${errorMessage}`;
  }
  return `${statusPrefix}${errorType || errorMessage}`;
}

export function rowStatus(
  row: Pick<RequestLogRow, "http_status" | "error_type" | "error_message">,
): LogRowStatusDisplay {
  const errorType = row.error_type?.trim() || "";
  const tooltip = formatLogErrorTooltip(row);
  if (row.http_status === null || row.http_status === undefined) {
    return errorType
      ? {
          tone: "error",
          label: t("失败"),
          tooltip,
        }
      : {
          tone: "normal",
          label: "—",
          tooltip: null,
        };
  }
  if (row.http_status >= 500)
    return {
      tone: "error",
      label: String(row.http_status),
      tooltip,
    };
  if (row.http_status >= 400)
    return {
      tone: "warning",
      label: String(row.http_status),
      tooltip,
    };
  if (errorType) {
    if (errorType === "client_disconnected") {
      return {
        tone: "warning",
        label: t("{{status}} · 断流", { status: row.http_status }),
        tooltip,
      };
    }
    if (errorType === "response_cancelled") {
      return {
        tone: "warning",
        label: t("{{status}} · 已取消", { status: row.http_status }),
        tooltip,
      };
    }
    if (errorType === "response_incomplete") {
      return {
        tone: "warning",
        label: t("{{status}} · 未完成", { status: row.http_status }),
        tooltip,
      };
    }
    if (
      errorType === "upstream_timeout" ||
      errorType === "upstream_stream_timeout"
    ) {
      return {
        tone: "error",
        label: t("{{status}} · 流超时", { status: row.http_status }),
        tooltip,
      };
    }
    return {
      tone: "error",
      label: t("{{status}} · 流异常", { status: row.http_status }),
      tooltip,
    };
  }
  return {
    tone: "normal",
    label: String(row.http_status),
    tooltip: null,
  };
}
function formatMaybeMs(value: number | null | undefined) {
  return typeof value === "number" && Number.isFinite(value)
    ? formatMs(value)
    : "—";
}
function primaryLatency(row: RequestLogRow) {
  return row.duration_ms ?? row.t_first_token_ms ?? row.t_first_byte_ms ?? null;
}
function isWsSession(row: RequestLogRow) {
  return row.span_kind === "ws_session";
}
function transportLabel(row: RequestLogRow) {
  if (row.span_kind === "ws_session") return "WS";
  if (row.span_kind === "ws_session_close") return "WS Close";
  if (row.transport === "ws_setup") return "WS Setup";
  if (row.transport === "ws_http_bridge") return "HTTP Bridge";
  if (row.transport === "ws_native") return "Native WS";
  if (row.transport === "ws") return "WS";
  return "HTTP";
}
function transportTone(
  row: RequestLogRow,
): "normal" | "warning" | "error" | "disabled" {
  if (row.transport === "ws_http_bridge") return "warning";
  if (row.transport === "ws_setup") return "error";
  if (row.transport === "ws_native" || row.transport === "ws") return "normal";
  return "disabled";
}
export function LogsPage(props: LogsPageProps) {
  const { t } = useI18n();
  const endpoints = useRemoteResource(props.settings, loadLogEndpoints, props.refreshKey);
  const [searchParams] = useSearchParams();
  const search = searchParams.toString();
  const [filters, setFilters] = useState<LogFilters>(() => logFiltersFromSearch(search));
  const [advancedOpen, setAdvancedOpen] = useState(() =>
    Boolean(
      filters.providerId ||
        filters.endpointId ||
        filters.timeFrom ||
        filters.timeTo,
    ),
  );
  const [rows, setRows] = useState<RequestLogRow[]>([]);
  const [loading, setLoading] = useState(false);
  const [selected, setSelected] = useState<RequestLogRow | null>(null);
  const [expandedSessions, setExpandedSessions] = useState<
    Record<string, boolean>
  >({});
  const [visibleColumns, setVisibleColumns] =
    useState<LogColumnId[]>(DEFAULT_LOG_COLUMNS);
  const [columnMenuAnchor, setColumnMenuAnchor] = useState<HTMLElement | null>(
    null,
  );
  const [page, setPage] = useState(0);
  const [pageSize, setPageSize] = useState(50);
  const [query, setQuery] = useState(() => ({ filters: logFiltersFromSearch(search), revision: 0 }));
  const previousSearch = useRef(search);
  useEffect(() => {
    if (previousSearch.current === search) return;
    previousSearch.current = search;
    const next = logFiltersFromSearch(search);
    setFilters(next);
    setPage(0);
    setAdvancedOpen(
      Boolean(
        next.providerId || next.endpointId || next.timeFrom || next.timeTo,
      ),
    );
    setQuery((current) => ({ filters: next, revision: current.revision + 1 }));
  }, [search]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const requestSequence = useRef(0);
  const preferenceSequence = useRef(0);
  const filterValidation = useMemo(
    () => validateLogFilters(filters),
    [filters],
  );
  const submitQuery = (next = filters) => {
    if (validateLogFilters(next).hasError) {
      setAdvancedOpen(true);
      return;
    }
    setPage(0);
    setQuery((current) => ({ filters: next, revision: current.revision + 1 }));
  };
  const providerNameMap = useMemo(
    () =>
      new Map(
        props.providers.map((item) => [item.provider.id, item.provider.name]),
      ),
    [props.providers],
  );
  const endpointNameMap = useMemo(
    () =>
      new Map(
        (endpoints.data ?? []).map((endpoint) => [endpoint.id, endpoint.name] as const),
      ),
    [endpoints.data],
  );
  const apiKeyNameMap = useMemo(
    () =>
      new Map(props.apiKeys.map((item) => [item.apiKey.id, item.apiKey.name])),
    [props.apiKeys],
  );
  const endpointOptions = useMemo(() => {
    const providerId = filters.providerId;
    return (endpoints.data ?? [])
      .filter((endpoint) => !providerId || String(endpoint.provider_id) === providerId)
      .map((endpoint) => ({
        value: String(endpoint.id),
        label: `${endpoint.provider_name} / ${endpoint.name}`,
      }));
  }, [filters.providerId, endpoints.data]);
  const loadLogs = async () => {
    const sequence = ++requestSequence.current;
    setLoadError(null);
    setLoading(true);
    try {
      if (!props.settings.adminToken.trim()) {
        setRows([]);
        return;
      }
      const current = query.filters;
      if (validateLogFilters(current).hasError) {
        setRows([]);
        return;
      }
      const result = await loadRequestLogs(props.settings, {
        page: page + 1,
        page_size: pageSize,
        query: current.query || undefined,
        model: current.model || undefined,
        api_key_id: current.apiKeyId ? Number(current.apiKeyId) : undefined,
        provider_id: current.providerId
          ? Number(current.providerId)
          : undefined,
        endpoint_id: current.endpointId
          ? Number(current.endpointId)
          : undefined,
        api_format: current.apiFormat || undefined,
        status_filter:
          current.statusClass === "anomaly" ||
          current.statusClass === "2xx_anomaly"
            ? current.statusClass
            : undefined,
        status_class:
          current.statusClass === "2" ||
          current.statusClass === "4" ||
          current.statusClass === "5"
            ? Number(current.statusClass)
            : undefined,
        duration_ms_min: current.durationMin
          ? Number(current.durationMin)
          : undefined,
        duration_ms_max: current.durationMax
          ? Number(current.durationMax)
          : undefined,
        total_tokens_min: current.tokenMin
          ? Number(current.tokenMin)
          : undefined,
        total_tokens_max: current.tokenMax
          ? Number(current.tokenMax)
          : undefined,
        usage_observed: current.usageObserved
          ? current.usageObserved === "true"
          : undefined,
        reasoning_output_tokens_min: current.reasoningMin
          ? Number(current.reasoningMin)
          : undefined,
        reasoning_output_tokens_max: current.reasoningMax
          ? Number(current.reasoningMax)
          : undefined,
        time_from_ms: current.timeFromMs ?? datetimeLocalToMs(current.timeFrom),
        time_to_ms: current.timeToMs ?? datetimeLocalToMs(current.timeTo),
      });
      if (sequence === requestSequence.current) {
        setRows(result);
        setExpandedSessions({});
      }
    } catch (error) {
      if (sequence === requestSequence.current) {
        setLoadError(
          error instanceof Error ? error.message : t("读取日志失败。"),
        );
        setRows([]);
      }
    } finally {
      if (sequence === requestSequence.current) setLoading(false);
    }
  };
  useEffect(() => {
    if (props.settings.adminToken.trim()) {
      void loadConsolePreferences(props.settings)
        .then((preferences) => {
          setVisibleColumns(
            sanitizeLogColumns(preferences.log_visible_columns),
          );
        })
        .catch((error) =>
          props.onMessage(
            error instanceof Error ? error.message : "读取日志列偏好失败。",
          ),
        );
    }
  }, []);
  useEffect(() => {
    void loadLogs();
    return () => {
      requestSequence.current += 1;
    };
  }, [
    query,
    page,
    pageSize,
    props.refreshKey,
    props.settings.apiBase,
    props.settings.adminToken,
  ]);
  const filteredRows = useMemo(
    () => [...rows].sort((left, right) => right.time_ms - left.time_ms),
    [rows],
  );
  const visibleRows = useMemo(() => {
    const all = filteredRows;
    const visibleIds = new Set(all.map((row) => row.id));
    const children = new Set(
      all
        .filter((row) => row.parent_id && visibleIds.has(row.parent_id))
        .map((row) => row.id),
    );
    const byParent = new Map<string, RequestLogRow[]>();
    for (const row of all) {
      if (!row.parent_id) continue;
      const group = byParent.get(row.parent_id) ?? [];
      group.push(row);
      byParent.set(row.parent_id, group);
    }
    for (const group of byParent.values()) {
      group.sort((left, right) => left.time_ms - right.time_ms);
    }
    const out: Array<{
      row: RequestLogRow;
      depth: number;
      children: RequestLogRow[];
    }> = [];
    for (const row of all) {
      if (children.has(row.id)) continue;
      const rowChildren = byParent.get(row.id) ?? [];
      out.push({
        row,
        depth: 0,
        children: rowChildren,
      });
      if (expandedSessions[row.id]) {
        rowChildren.forEach((child) =>
          out.push({
            row: child,
            depth: 1,
            children: [],
          }),
        );
      }
    }
    return out;
  }, [expandedSessions, filteredRows]);
  const errorCount = useMemo(
    () => filteredRows.filter(isAnomalyLogRow).length,
    [filteredRows],
  );
  const pageSummary = useMemo(() => {
    let totalTokens = 0;
    let totalCostUsd = new Decimal(0);
    let pricedCount = 0;
    for (const row of filteredRows) {
      if (row.usage_observed) {
        totalTokens +=
          row.input_tokens +
          row.output_tokens +
          row.cache_read_input_tokens +
          row.cache_creation_input_tokens;
      }
      const p = calculateRequestPricing(row, row.usage_observed, row.pricing);
      if (p.status === "priced" && p.totalUsd) {
        totalCostUsd = totalCostUsd.add(p.totalUsd);
        pricedCount += 1;
      }
    }
    return { totalTokens, totalCostUsd, pricedCount };
  }, [filteredRows]);

  const exportRows = (format: "csv" | "json") => {
    if (!filteredRows.length) return;
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    let blob: Blob;
    let filename: string;
    if (format === "json") {
      blob = new Blob([JSON.stringify(filteredRows, null, 2)], {
        type: "application/json;charset=utf-8",
      });
      filename = `faro-logs-${stamp}.json`;
    } else {
      const esc = (v: unknown) => {
        const s = v == null ? "" : String(v);
        return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
      };
      const headers = [
        "id",
        "time",
        "model",
        "api_format",
        "api_key",
        "provider",
        "status",
        "error_type",
        "duration_ms",
        "ttft_ms",
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "cost_usd",
      ];
      const lines = [headers.join(",")];
      for (const row of filteredRows) {
        const pricing = calculateRequestPricing(
          row,
          row.usage_observed,
          row.pricing,
        );
        lines.push(
          [
            row.id,
            formatDateTime(row.time_ms),
            row.model ?? "",
            row.api_format,
            apiKeyNameMap.get(row.api_key_id) ?? row.api_key_id,
            row.provider_id != null
              ? (providerNameMap.get(row.provider_id) ?? row.provider_id)
              : "",
            row.http_status ?? "",
            row.error_type ?? "",
            row.duration_ms ?? "",
            row.t_first_token_ms ?? "",
            row.input_tokens,
            row.output_tokens,
            row.cache_read_input_tokens,
            row.cache_creation_input_tokens,
            pricing.status === "priced" && pricing.totalUsd
              ? pricing.totalUsd.toFixed(6)
              : "",
          ]
            .map(esc)
            .join(","),
        );
      }
      blob = new Blob([`\uFEFF${lines.join("\n")}`], {
        type: "text/csv;charset=utf-8",
      });
      filename = `faro-logs-${stamp}.csv`;
    }
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = filename;
    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);
    URL.revokeObjectURL(url);
    props.onMessage(
      t("已导出 {{count}} 条日志 ({{format}})。", {
        count: filteredRows.length,
        format: format.toUpperCase(),
      }),
    );
  };
  const visibleColumnDefinitions = useMemo(
    () => visibleColumns.map((id) => LOG_COLUMN_DEFINITION_MAP.get(id)!),
    [visibleColumns],
  );
  const copyField = async (value: string, label: string) => {
    if (!navigator?.clipboard) {
      props.onMessage(t("当前环境不支持复制。"));
      return;
    }
    await navigator.clipboard.writeText(value);
    props.onMessage(
      t("{{label}} 已复制。", {
        label: t(label),
      }),
    );
  };
  const saveVisibleColumns = async (
    next: LogColumnId[],
    previous: LogColumnId[],
  ) => {
    const sequence = ++preferenceSequence.current;
    setVisibleColumns(next);
    try {
      const saved = await updateConsolePreferences(props.settings, {
        log_visible_columns: next,
      });
      if (sequence === preferenceSequence.current)
        setVisibleColumns(sanitizeLogColumns(saved.log_visible_columns));
    } catch (error) {
      if (sequence !== preferenceSequence.current) return;
      setVisibleColumns(previous);
      props.onMessage(
        error instanceof Error ? error.message : "保存日志列偏好失败。",
      );
    }
  };
  const toggleColumn = (column: LogColumnId) => {
    const previous = visibleColumns;
    const next = previous.includes(column)
      ? previous.filter((item) => item !== column)
      : [...previous, column];
    if (next.length === 0) return;
    void saveVisibleColumns(next, previous);
  };
  return (
    <Box
      sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}
      onKeyDown={(event) => {
        if (event.key === "Enter" && event.target instanceof HTMLInputElement) {
          event.preventDefault();
          submitQuery();
        }
      }}
    >
      <Stack spacing={2}>
        {endpoints.error ? (
          <Alert severity="warning" action={
            <Button disabled={endpoints.loading} onClick={() => void endpoints.reload()}>{t("重试")}</Button>
          }>
            {endpoints.error}
          </Alert>
        ) : null}
        <Box
          sx={{
            display: "flex",
            alignItems: "center",
            flexWrap: "wrap",
            gap: 2,
          }}
        >
          <Box
            sx={{
              display: "flex",
              flexWrap: "wrap",
              alignItems: "center",
              gap: 1.25,
              flex: 1,
              minWidth: 0,
            }}
          >
            {
              <>
                <TextField
                  fullWidth={false}
                  value={filters.query}
                  placeholder={t("搜索请求 ID、模型或错误")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      query: event.target.value,
                    }))
                  }
                  label={t("搜索请求 ID、模型或错误")}
                  sx={{
                    flex: { sm: "1 1 220px" },
                    maxWidth: { sm: 300 },
                    width: { xs: "100%", sm: "auto" },
                  }}
                />
                <Select
                  inputProps={{ "aria-label": t("全部状态") }}
                  displayEmpty
                  value={filters.statusClass}
                  sx={{ width: { xs: "100%", sm: 172 } }}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      statusClass: event.target.value as LogStatusFilterValue,
                    }))
                  }
                >
                  <MenuItem value="">{t("全部状态")}</MenuItem>
                  <MenuItem value="anomaly">{t("全部异常")}</MenuItem>
                  <MenuItem value="2xx_anomaly">{t("2xx 流中断")}</MenuItem>
                  <MenuItem value="4">4xx</MenuItem>
                  <MenuItem value="5">5xx</MenuItem>
                  <MenuItem value="2">2xx</MenuItem>
                </Select>
                <Select
                  inputProps={{ "aria-label": t("全部密钥") }}
                  displayEmpty
                  value={filters.apiKeyId}
                  sx={{ width: { xs: "100%", sm: 164 } }}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      apiKeyId: event.target.value,
                    }))
                  }
                >
                  <MenuItem value="">{t("全部密钥")}</MenuItem>
                  {props.apiKeys.map((item) => (
                    <MenuItem key={item.apiKey.id} value={item.apiKey.id}>
                      {item.apiKey.name}
                    </MenuItem>
                  ))}
                </Select>
                <TextField
                  fullWidth={false}
                  value={filters.model}
                  placeholder={t("模型")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      model: event.target.value,
                    }))
                  }
                  label={t("模型")}
                  sx={{ width: { xs: "100%", sm: 176 } }}
                />
                <Select
                  inputProps={{ "aria-label": t("全部请求类型") }}
                  displayEmpty
                  value={filters.apiFormat}
                  sx={{ width: { xs: "100%", sm: 184 } }}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      apiFormat: event.target.value as LogFilters["apiFormat"],
                    }))
                  }
                >
                  <MenuItem value="">{t("全部请求类型")}</MenuItem>
                  {REQUEST_TYPE_OPTIONS.map((option) => (
                    <MenuItem key={option.value} value={option.value}>
                      {option.endpoint}
                    </MenuItem>
                  ))}
                </Select>
              </>
            }
          </Box>
          <Stack direction="row" spacing={1}>
            {
              <Box sx={{ display: "flex", gap: "0.5rem" }}>
                <Button
                  type="button"
                  size="small"
                  onClick={() => submitQuery()}
                  disabled={loading || filterValidation.hasError}
                >
                  <Search
                    sx={{
                      marginRight: "0.5rem",
                      width: "0.75rem",
                      height: "0.75rem",
                    }}
                  />
                  {loading ? t("查询中") : t("查询")}
                </Button>
                <Button
                  type="button"
                  size="small"
                  variant="text"
                  onClick={() => {
                    setFilters(EMPTY_FILTERS);
                    submitQuery(EMPTY_FILTERS);
                  }}
                >
                  {t("重置")}
                </Button>
              </Box>
            }
          </Stack>
        </Box>
        <Accordion
          expanded={advancedOpen}
          onChange={() => setAdvancedOpen((value) => !value)}
          disableGutters
        >
          <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
            {t("高级筛选")}
          </AccordionSummary>
          <AccordionDetails
            sx={{
              display: "grid",
              gap: 1.5,
              alignItems: "start",
              gridTemplateColumns: {
                xs: "1fr",
                sm: "repeat(2, minmax(0, 1fr))",
                lg: "repeat(4, minmax(0, 1fr))",
              },
            }}
          >
            {
              <>
                <Select
                  inputProps={{ "aria-label": t("全部上游") }}
                  displayEmpty
                  value={filters.providerId}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      providerId: event.target.value,
                      endpointId: "",
                    }))
                  }
                >
                  <MenuItem value="">{t("全部上游")}</MenuItem>
                  {props.providers.map((item) => (
                    <MenuItem key={item.provider.id} value={item.provider.id}>
                      {item.provider.name}
                    </MenuItem>
                  ))}
                </Select>
                <Select
                  inputProps={{ "aria-label": t("全部目标") }}
                  displayEmpty
                  value={filters.endpointId}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      endpointId: event.target.value,
                    }))
                  }
                >
                  <MenuItem value="">{t("全部目标")}</MenuItem>
                  {endpointOptions.map((item) => (
                    <MenuItem key={item.value} value={item.value}>
                      {item.label}
                    </MenuItem>
                  ))}
                </Select>
                <TextField
                  type="datetime-local"
                  value={filters.timeFrom}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      timeFrom: event.target.value,
                      timeFromMs: undefined,
                    }))
                  }
                  label={t("开始时间")}
                  error={Boolean(
                    filterValidation.timeFromError ||
                      filterValidation.timeToError,
                  )}
                  helperText={filterValidation.timeFromError ?? undefined}
                  slotProps={{
                    inputLabel: { shrink: true },
                    htmlInput: { max: filters.timeTo || undefined },
                  }}
                />
                <TextField
                  type="datetime-local"
                  value={filters.timeTo}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      timeTo: event.target.value,
                      timeToMs: undefined,
                    }))
                  }
                  label={t("结束时间")}
                  error={Boolean(filterValidation.timeToError)}
                  helperText={filterValidation.timeToError ?? undefined}
                  slotProps={{
                    inputLabel: { shrink: true },
                    htmlInput: { min: filters.timeFrom || undefined },
                  }}
                />
                <TextField
                  value={filters.durationMin}
                  placeholder={t("延迟下限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      durationMin: event.target.value,
                    }))
                  }
                  label={t("延迟下限")}
                  error={Boolean(filterValidation.durationMinError)}
                  helperText={filterValidation.durationMinError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <TextField
                  value={filters.durationMax}
                  placeholder={t("延迟上限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      durationMax: event.target.value,
                    }))
                  }
                  label={t("延迟上限")}
                  error={Boolean(filterValidation.durationMaxError)}
                  helperText={filterValidation.durationMaxError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <TextField
                  value={filters.tokenMin}
                  placeholder={t("用量下限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      tokenMin: event.target.value,
                    }))
                  }
                  label={t("用量下限")}
                  error={Boolean(filterValidation.tokenMinError)}
                  helperText={filterValidation.tokenMinError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <TextField
                  value={filters.tokenMax}
                  placeholder={t("用量上限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      tokenMax: event.target.value,
                    }))
                  }
                  label={t("用量上限")}
                  error={Boolean(filterValidation.tokenMaxError)}
                  helperText={filterValidation.tokenMaxError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <TextField
                  value={filters.reasoningMin}
                  placeholder={t("思考下限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      reasoningMin: event.target.value,
                    }))
                  }
                  label={t("思考下限")}
                  error={Boolean(filterValidation.reasoningMinError)}
                  helperText={filterValidation.reasoningMinError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <TextField
                  value={filters.reasoningMax}
                  placeholder={t("思考上限")}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      reasoningMax: event.target.value,
                    }))
                  }
                  label={t("思考上限")}
                  error={Boolean(filterValidation.reasoningMaxError)}
                  helperText={filterValidation.reasoningMaxError ?? undefined}
                  slotProps={{ htmlInput: { inputMode: "numeric" } }}
                />
                <Select
                  inputProps={{ "aria-label": t("全部用量") }}
                  displayEmpty
                  value={filters.usageObserved}
                  sx={{
                    width: { xs: "100%", sm: 164 },
                    justifySelf: "start",
                  }}
                  onChange={(event) =>
                    setFilters((current) => ({
                      ...current,
                      usageObserved: event.target
                        .value as LogFilters["usageObserved"],
                    }))
                  }
                >
                  <MenuItem value="">{t("全部用量")}</MenuItem>
                  <MenuItem value="true">{t("已返回用量")}</MenuItem>
                  <MenuItem value="false">{t("未返回用量")}</MenuItem>
                </Select>
              </>
            }
          </AccordionDetails>
        </Accordion>
      </Stack>

      <Box sx={{ display: "grid", gap: "1rem" }}>
        <Card
          sx={{
            overflow: "hidden",
            borderRadius: "8px",
            borderStyle: "solid",
            borderWidth: "1px",
            borderColor: "var(--mui-palette-divider)",
            backgroundColor: "var(--mui-palette-background-paper)",
            boxShadow: "none",
          }}
        >
          <Box
            sx={{
              display: "flex",
              flexDirection: "column",
              gap: "0.5rem",
              padding: "1rem",
              paddingBottom: "1rem",
            }}
          >
            <Box
              sx={{
                display: "flex",
                flexWrap: "wrap",
                alignItems: "center",
                justifyContent: "space-between",
                gap: "0.625rem",
                rowGap: "0.5rem",
              }}
            >
              <Box>
                <Typography
                  sx={{
                    fontSize: "0.875rem",
                    lineHeight: "calc(1.25 / 0.875)",
                    fontWeight: "600",
                    letterSpacing: "0em",
                    color: "var(--mui-palette-text-primary)",
                  }}
                  component="div"
                >
                  {t("结果")}
                </Typography>
                <Typography
                  sx={{
                    marginTop: "0.125rem",
                    fontSize: "0.75rem",
                    textTransform: "uppercase",
                    letterSpacing: "0.05em",
                    color: "var(--mui-palette-text-secondary)",
                  }}
                  component="div"
                >
                  {t("默认按最近时间排序。")}
                </Typography>
              </Box>
              <Box
                sx={{
                  display: "flex",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "flex-end",
                  gap: "0.5rem",
                }}
              >
                <Button
                  type="button"
                  size="small"
                  variant="outlined"
                  disabled={filteredRows.length === 0}
                  startIcon={<DownloadOutlined fontSize="small" />}
                  onClick={() => exportRows("csv")}
                >
                  {t("导出 CSV")}
                </Button>
                <Button
                  type="button"
                  size="small"
                  variant="outlined"
                  disabled={filteredRows.length === 0}
                  startIcon={<DownloadOutlined fontSize="small" />}
                  onClick={() => exportRows("json")}
                >
                  {t("导出 JSON")}
                </Button>
                <Button
                  type="button"
                  size="small"
                  variant="outlined"
                  aria-haspopup="menu"
                  aria-expanded={columnMenuAnchor ? "true" : undefined}
                  onClick={(event) => setColumnMenuAnchor(event.currentTarget)}
                >
                  <Columns3
                    sx={{
                      marginRight: "0.375rem",
                      width: "0.75rem",
                      height: "0.75rem",
                    }}
                    aria-hidden="true"
                  />
                  {t("列")}
                </Button>
                {filteredRows.length > 0 ? (
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={{ fontVariantNumeric: "tabular-nums" }}
                  >
                    {t("本页 Token {{tokens}}", {
                      tokens: formatCompactInteger(pageSummary.totalTokens),
                    })}
                    {pageSummary.pricedCount > 0
                      ? ` · ${formatUsd(pageSummary.totalCostUsd)}`
                      : ""}
                  </Typography>
                ) : null}
                {(() => {
                  const anomalyFilterActive =
                    query.filters.statusClass === "anomaly";
                  return (
                    <Tooltip
                      describeChild
                      title={
                        anomalyFilterActive
                          ? t("点击恢复全部状态")
                          : t("点击仅看异常请求")
                      }
                    >
                      <Chip
                        clickable
                        variant={
                          anomalyFilterActive || errorCount > 0
                            ? "filled"
                            : "outlined"
                        }
                        color={
                          errorCount > 0 || anomalyFilterActive
                            ? "warning"
                            : "success"
                        }
                        onClick={() => {
                          const nextStatus: LogStatusFilterValue =
                            anomalyFilterActive ? "" : "anomaly";
                          const next = {
                            ...filters,
                            statusClass: nextStatus,
                          };
                          setFilters(next);
                          submitQuery(next);
                        }}
                        label={t("{{count}} 条异常", {
                          count: errorCount,
                        })}
                      />
                    </Tooltip>
                  );
                })()}
                <Box
                  sx={{
                    borderRadius: "8px",
                    borderStyle: "solid",
                    borderWidth: "1px",
                    borderColor: "var(--mui-palette-divider)",
                    backgroundColor: "transparent",
                    paddingInline: "0.625rem",
                    paddingBlock: "0.125rem",
                    fontSize: "0.75rem",
                    textTransform: "uppercase",
                    letterSpacing: "0.1em",
                    color: "var(--mui-palette-text-secondary)",
                  }}
                >
                  {t("本页")} {formatCompactInteger(filteredRows.length)}
                </Box>
              </Box>
            </Box>
            <Menu
              anchorEl={columnMenuAnchor}
              open={!!columnMenuAnchor}
              onClose={() => setColumnMenuAnchor(null)}
              slotProps={{
                paper: {
                  sx: {
                    maxHeight: 480,
                    minWidth: 240,
                    bgcolor: "background.default",
                    opacity: 1,
                    border: "1px solid",
                    borderColor: "divider",
                    boxShadow: 8,
                  },
                },
              }}
            >
              {LOG_COLUMN_DEFINITIONS.map((column) => (
                <MenuItem
                  key={column.id}
                  dense
                  disabled={
                    visibleColumns.length === 1 &&
                    visibleColumns.includes(column.id)
                  }
                  onClick={() => toggleColumn(column.id)}
                >
                  <Checkbox
                    checked={visibleColumns.includes(column.id)}
                    size="small"
                  />
                  <ListItemText primary={t(column.label)} />
                </MenuItem>
              ))}
              <MenuItem
                divider
                onClick={() =>
                  void saveVisibleColumns(
                    [...DEFAULT_LOG_COLUMNS],
                    visibleColumns,
                  )
                }
              >
                <ListItemText primary={t("恢复默认")} />
              </MenuItem>
            </Menu>
          </Box>
          {loading && rows.length > 0 ? <LinearProgress aria-label={t("加载日志")} /> : null}
          {loadError ? (
            <Alert
              severity="error"
              action={
                <Button
                  variant="text"
                  onClick={() => submitQuery(query.filters)}
                >
                  {t("重试")}
                </Button>
              }
            >
              {loadError}
            </Alert>
          ) : null}
          <CardContent
            sx={{
              padding: "0",
              borderTopStyle: "solid",
              borderTopWidth: "1px",
              borderColor:
                "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
            }}
          >
            {loading && rows.length === 0 ? (
              <TableSkeleton
                ariaLabel={t("加载日志")}
                rows={6}
                minWidth={900}
                containerSx={{
                  maxHeight: { xs: "65dvh", md: "min(70dvh, 48rem)" },
                }}
                columns={[
                  { label: "", width: 32, skeletonWidth: 14 },
                  ...visibleColumnDefinitions.map((column) => ({
                    label: t(column.label),
                  })),
                  {
                    label: t("详情"),
                    align: "right",
                    skeletonWidth: 42,
                  },
                ]}
              />
            ) : rows.length > 0 ? (
              <TableContainer
                data-testid="request-log-table-container"
                sx={[
                  { maxWidth: "100%", overflow: "auto" },
                  { maxHeight: { xs: "65dvh", md: "min(70dvh, 48rem)" } },
                ]}
              >
                <Table
                  stickyHeader
                  aria-label={t("请求日志")}
                  size="small"
                  sx={{ minWidth: 900 }}
                >
                  <TableHead>
                    <TableRow>
                      <TableCell aria-label={t("展开控制")} />
                      {visibleColumnDefinitions.map((column) => (
                        <TableCell
                          key={column.id}
                          data-column-id={column.id}
                          sx={{ whiteSpace: "nowrap" }}
                        >
                          {t(column.label)}
                        </TableCell>
                      ))}
                      <TableCell>{t("详情")}</TableCell>
                    </TableRow>
                  </TableHead>
                  <TableBody>
                    {visibleRows.map((item) => {
                      const row = item.row;
                      const hasChildren = item.children.length > 0;
                      return (
                        <TableRow
                          key={row.id}
                          hover
                          sx={{
                            ...{ cursor: "pointer" },
                            ...(item.depth > 0
                              ? {
                                  borderLeftStyle: "solid",
                                  borderLeftWidth: "2px",
                                  borderLeftColor:
                                    "color-mix(in oklab, var(--mui-palette-primary-main) 30%, transparent)",
                                  backgroundColor:
                                    "color-mix(in oklab, var(--mui-palette-action-hover) 10%, transparent)",
                                }
                              : {}),
                            ...{},
                          }}
                          onClick={() => setSelected(row)}
                        >
                          <TableCell sx={{ pl: item.depth > 0 ? 3 : 1 }}>
                            {hasChildren ? (
                              <IconButton
                                type="button"
                                size="small"

                                sx={{ width: "2rem", height: "2rem" }}
                                aria-label={
                                  expandedSessions[row.id]
                                    ? t("收起 WS 日志")
                                    : t("展开 WS 日志")
                                }
                                onClick={(event) => {
                                  event.stopPropagation();
                                  setExpandedSessions((current) => ({
                                    ...current,
                                    [row.id]: !current[row.id],
                                  }));
                                }}
                              >
                                {expandedSessions[row.id] ? (
                                  <ChevronDown
                                    sx={{ width: "0.75rem", height: "0.75rem" }}
                                    aria-hidden="true"
                                  />
                                ) : (
                                  <ChevronRight
                                    sx={{ width: "0.75rem", height: "0.75rem" }}
                                    aria-hidden="true"
                                  />
                                )}
                              </IconButton>
                            ) : null}
                          </TableCell>
                          {visibleColumns.map((id) => {
                            return (
                              <TableCell
                                key={id}
                                data-column-id={id}
                                sx={{ maxWidth: 320, overflowWrap: "break-word" }}
                              >
                                <LogColumnValue
                                  id={id}
                                  row={row}
                                  providerNameMap={providerNameMap}
                                  endpointNameMap={endpointNameMap}
                                  apiKeyNameMap={apiKeyNameMap}
                                />
                              </TableCell>
                            );
                          })}
                          <TableCell>
                            <Button
                              variant="text"
                              onClick={() => setSelected(row)}
                              aria-label={t("查看请求 {{id}} 详情", {
                                id: row.id,
                              })}
                            >
                              {t("详情")}
                            </Button>
                          </TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
                {visibleRows.length === 0 ? (
                  <Box sx={{ py: 6, px: 2, textAlign: "center" }}>
                    <Typography variant="subtitle1">
                      {t("未找到日志")}
                    </Typography>
                    <Typography color="text.secondary" sx={{ mt: 1 }}>
                      {t("尝试放宽筛选条件。")}
                    </Typography>
                    <Box sx={{ mt: 2 }}>
                      {
                        <Button
                          type="button"
                          variant="text"
                          onClick={() => {
                            setFilters(EMPTY_FILTERS);
                            submitQuery(EMPTY_FILTERS);
                          }}
                        >
                          {t("清空筛选")}
                        </Button>
                      }
                    </Box>
                  </Box>
                ) : null}
              </TableContainer>
            ) : (
              <Box sx={{ py: 6, px: 2, textAlign: "center" }}>
                <Typography variant="subtitle1">{t("暂无日志")}</Typography>
                <Typography color="text.secondary" sx={{ mt: 1 }}>
                  {t("有流量后会显示。")}
                </Typography>
              </Box>
            )}
          </CardContent>
        </Card>
      </Box>

      <TablePagination
        getItemAriaLabel={(type) =>
          t(
            type === "next"
              ? "下一页"
              : type === "previous"
                ? "上一页"
                : type === "first"
                  ? "首页"
                  : "末页",
          )
        }
        component="div"
        count={-1}
        page={page}
        rowsPerPage={pageSize}
        rowsPerPageOptions={[25, 50, 100]}
        labelRowsPerPage={t("每页")}
        labelDisplayedRows={() =>
          rows.length
            ? t("第 {{from}}–{{to}} 条", {
                from: page * pageSize + 1,
                to: page * pageSize + rows.length,
              })
            : t("暂无日志")
        }
        onPageChange={(_, next) => setPage(next)}
        onRowsPerPageChange={(event) => {
          setPageSize(Number(event.target.value));
          setPage(0);
        }}
        slotProps={{
          actions: {
            nextButton: {
              disabled: loading || !!loadError || rows.length < pageSize,
            },
            previousButton: { disabled: loading || page === 0 },
          },
          select: { disabled: loading },
        }}
      />
      <Drawer
        anchor="right"
        open={!!selected}
        onClose={() => setSelected(null)}
        slotProps={{
          paper: {
            role: "dialog",
            "aria-modal": true,
            "aria-label": t(selected?.id ?? "日志详情"),
            sx: { width: { xs: "100%", sm: 720 }, maxWidth: "100%" },
          },
        }}
      >
        <Box
          sx={{
            display: "flex",
            alignItems: "flex-start",
            gap: 2,
            px: 3,
            py: 2.25,
            borderBottom: 1,
            borderColor: "divider",
          }}
        >
          <Box sx={{ flex: 1, minWidth: 0 }}>
            <Stack direction="row" sx={{ alignItems: "center", gap: 0.5, minWidth: 0 }}>
              <Typography
                component="h2"
                variant="h2"
                sx={{
                  overflowWrap: "anywhere",
                  fontFamily: "ui-monospace, SFMono-Regular, Consolas, monospace",
                  fontSize: 13.5,
                  fontWeight: 600,
                }}
              >
                {t(selected?.id ?? "日志详情")}
              </Typography>
              {selected ? (
                <Tooltip title={t("复制 {{label}}", { label: t("请求 ID") })}>
                  <IconButton
                    size="small"
                    aria-label={t("复制 {{label}}", { label: t("请求 ID") })}
                    onClick={() => void copyField(selected.id, "请求 ID")}
                    sx={{ p: 0.375, color: "text.secondary", "& .MuiSvgIcon-root": { fontSize: 14 } }}
                  >
                    <Copy fontSize="small" />
                  </IconButton>
                </Tooltip>
              ) : null}
            </Stack>
            <Typography variant="caption" color="text.secondary" sx={{ mt: 0.5, display: "block", fontSize: 12 }}>
              {selected
                ? `${formatDateTime(selected!.time_ms)} · ${formatModelName(selected!.model)}`
                : undefined}
            </Typography>
          </Box>
          <IconButton aria-label={t("关闭")} onClick={() => setSelected(null)}>
            <CloseOutlined />
          </IconButton>
        </Box>
        <Box
          sx={{
            flex: 1,
            minHeight: 0,
            overflowY: "auto",
            overflowX: "hidden",
            p: { xs: 2, sm: 2.5 },
          }}
        >
          {selected
            ? ((rowSignal) => {
                const row = rowSignal;
                const status = rowStatus(row);
                const pricing = calculateRequestPricing(
                  row,
                  row.usage_observed,
                  row.pricing,
                );
                const pricingValue =
                  pricing.status === "priced"
                    ? formatUsd(pricing.totalUsd)
                    : t("未定价");
                const pricingReason =
                  pricing.status === "unpriced"
                    ? t(describeUnpricedReason(pricing.reason))
                    : null;
                const routeCandidates = row.routing_trace?.candidates ?? [];
                const routeRejections = row.routing_trace?.rejections ?? [];
                const statusToneMap = {
                  normal: "success",
                  warning: "warning",
                  error: "error",
                  disabled: "default",
                  draft: "default",
                  archived: "default",
                } as const;
                const approximateTtft = isEstimatedTtft(row);
                const detailFields: Array<{
                  label: string;
                  value: string;
                  copyValue?: string;
                  copyLabel?: string;
                  help?: string;
                  mono?: boolean;
                }> = [
                  ...(row.error_type
                    ? [
                        {
                          label: t("错误类型"),
                          value: row.error_type,
                          copyValue: row.error_type,
                          copyLabel: "错误类型",
                          mono: true,
                        },
                      ]
                    : []),
                  {
                    label: t("时间"),
                    value: formatDateTime(row.time_ms),
                  },
                  {
                    label: t("模型"),
                    value: formatModelName(row.model),
                    copyValue: formatModelName(row.model),
                    copyLabel: "模型",
                  },
                  {
                    label: t("上游"),
                    value: row.provider_id
                      ? (providerNameMap.get(row.provider_id) ??
                        `#${row.provider_id}`)
                      : "—",
                  },
                  {
                    label: t("目标"),
                    value: row.endpoint_id
                      ? (endpointNameMap.get(row.endpoint_id) ??
                        `#${row.endpoint_id}`)
                      : "—",
                  },
                  {
                    label: t("密钥"),
                    value:
                      apiKeyNameMap.get(row.api_key_id) ?? `#${row.api_key_id}`,
                  },
                  {
                    label: t("请求路径"),
                    value: formatRequestPath(
                      row.api_format,
                      row.upstream_api_format,
                    ),
                    copyValue: formatRequestPath(
                      row.api_format,
                      row.upstream_api_format,
                    ),
                    copyLabel: "请求路径",
                    mono: true,
                  },
                  {
                    label: t("客户端端点"),
                    value: formatRequestType(row.api_format),
                    mono: true,
                  },
                  {
                    label: t("上游端点"),
                    value: formatUpstreamEndpoint(row.upstream_api_format),
                    mono: true,
                  },
                  {
                    label: t("传输"),
                    value: transportLabel(row),
                  },
                  {
                    label: t("日志类型"),
                    value: row.span_kind,
                    mono: true,
                  },
                  {
                    label: t("服务档位"),
                    value: formatServiceTier(row.service_tier),
                  },
                  {
                    label: t("上游返回档位"),
                    value: row.service_tier ?? t("未确认"),
                  },
                  {
                    label: t("客户端请求档位"),
                    value: row.requested_service_tier ?? "—",
                  },
                  {
                    label: t("上游请求档位"),
                    value: row.upstream_service_tier ?? "—",
                  },
                  {
                    label: t("客户端思考级别"),
                    value: row.requested_reasoning_effort ?? "—",
                  },
                  {
                    label: t("上游思考级别"),
                    value: row.upstream_reasoning_effort ?? "—",
                    help: t("记录发送给上游的思考级别；未指定时不推断模型默认值。"),
                  },
                  {
                    label: t("平均输出速度"),
                    value: formatOutputRate(row),
                    help: t(OUTPUT_RATE_HELP),
                  },
                  {
                    label: t("请求 ID"),
                    value: row.id,
                    copyValue: row.id,
                    copyLabel: "请求 ID",
                    mono: true,
                  },
                  ...(row.ws_session_id
                    ? [
                        {
                          label: t("WS 会话"),
                          value: row.ws_session_id,
                          copyValue: row.ws_session_id,
                          copyLabel: "WS 会话",
                          mono: true,
                        },
                      ]
                    : []),
                  ...(row.parent_id
                    ? [
                        {
                          label: t("父日志"),
                          value: row.parent_id,
                          copyValue: row.parent_id,
                          copyLabel: "父日志",
                          mono: true,
                        },
                      ]
                    : []),
                ];
                return (
                  <Box
                    sx={{
                      display: "flex",
                      flexDirection: "column",
                      gap: 2,
                      minWidth: 0,
                    }}
                  >
                    <Paper
                      variant="outlined"
                      sx={{ px: 2.25, py: 1.75, borderRadius: 2, minWidth: 0 }}
                    >
                      <Box
                        sx={{
                          display: "grid",
                          gridTemplateColumns: {
                            xs: "repeat(2, minmax(0, 1fr))",
                            sm: "repeat(5, minmax(0, 1fr))",
                          },
                          gap: 1.5,
                          minWidth: 0,
                        }}
                      >
                        <Box sx={{ minWidth: 0 }}>
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            sx={{ display: "block", mb: 0.5 }}
                          >
                            {t("状态")}
                          </Typography>
                          {status.tooltip ? (
                            <Tooltip describeChild title={status.tooltip}>
                              <Box
                                component="span"
                                tabIndex={0}
                                sx={{ display: "inline-flex" }}
                              >
                                <Chip
                                  size="small"
                                  color={statusToneMap[status.tone]}
                                  label={status.label}
                                />
                              </Box>
                            </Tooltip>
                          ) : (
                            <Chip
                              size="small"
                              color={statusToneMap[status.tone]}
                              label={status.label}
                            />
                          )}
                        </Box>
                        <Box sx={{ minWidth: 0 }}>
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            sx={{ display: "block", mb: 0.5 }}
                          >
                            {t("首字节")}
                          </Typography>
                          <Typography
                            sx={{
                              fontSize: 15,
                              fontWeight: 600,
                              lineHeight: 1.3,
                              fontVariantNumeric: "tabular-nums",
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            {formatMaybeMs(row.t_first_byte_ms)}
                          </Typography>
                        </Box>
                        <Box sx={{ minWidth: 0 }}>
                          <Stack
                            direction="row"
                            sx={{ alignItems: "center", gap: 0.375, mb: 0.5 }}
                          >
                            <Typography variant="caption" color="text.secondary">
                              {t("TTFT")}
                            </Typography>
                            <Tooltip title={ttftHelp(row)}>
                              <HelpOutlineOutlined
                                sx={{ fontSize: 13, color: "text.disabled", cursor: "help" }}
                              />
                            </Tooltip>
                          </Stack>
                          <Typography
                            sx={{
                              fontSize: 15,
                              fontWeight: 600,
                              lineHeight: 1.3,
                              fontVariantNumeric: "tabular-nums",
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            {formatTtft(row)}
                          </Typography>
                        </Box>
                        <Box sx={{ minWidth: 0 }}>
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            sx={{ display: "block", mb: 0.5 }}
                          >
                            {t("总耗时")}
                          </Typography>
                          <Typography
                            sx={{
                              fontSize: 15,
                              fontWeight: 600,
                              lineHeight: 1.3,
                              fontVariantNumeric: "tabular-nums",
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            {formatMaybeMs(primaryLatency(row))}
                          </Typography>
                        </Box>
                        <Box sx={{ minWidth: 0 }}>
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            sx={{ display: "block", mb: 0.5 }}
                          >
                            {t("成本")}
                          </Typography>
                          {pricing.status === "unpriced" ? (
                            <Chip
                              size="small"
                              color="warning"
                              label={t("未定价")}
                            />
                          ) : (
                            <Typography
                              title={pricingValue}
                              sx={{
                                fontSize: 15,
                                fontWeight: 600,
                                lineHeight: 1.3,
                                fontVariantNumeric: "tabular-nums",
                                overflow: "hidden",
                                textOverflow: "ellipsis",
                                whiteSpace: "nowrap",
                              }}
                            >
                              {pricingValue}
                            </Typography>
                          )}
                        </Box>
                      </Box>
                      {approximateTtft ? (
                        <Typography
                          variant="caption"
                          color="text.secondary"
                          sx={{ display: "block", mt: 1.25, fontSize: 11.5 }}
                        >
                          {ttftHelp(row)}
                        </Typography>
                      ) : null}
                    </Paper>

                    {row.error_message ? (
                      <Alert
                        severity={
                          status.tone === "warning" ? "warning" : "error"
                        }
                        action={
                          <IconButton
                            type="button"
                            size="small"
                            color="inherit"
                            onClick={() =>
                              void copyField(
                                row.error_message ?? "",
                                "错误信息",
                              )
                            }
                            aria-label={t("复制 {{label}}", {
                              label: "错误信息",
                            })}
                          >
                            <Copy fontSize="small" aria-hidden="true" />
                          </IconButton>
                        }
                      >
                        <Typography
                          variant="caption"
                          sx={{ display: "block", fontWeight: 600, mb: 0.25 }}
                        >
                          {t("错误信息")}
                        </Typography>
                        <Typography
                          variant="body2"
                          sx={{
                            fontSize: 12.5,
                            fontFamily:
                              "ui-monospace, SFMono-Regular, Consolas, monospace",
                            overflowWrap: "anywhere",
                          }}
                        >
                          {row.error_message}
                        </Typography>
                      </Alert>
                    ) : null}

                    <Paper
                      variant="outlined"
                      sx={{ px: 2.25, py: 2, borderRadius: 2 }}
                    >
                      <Typography
                        component="div"
                        variant="subtitle1"
                        sx={{ fontSize: 13.5, fontWeight: 600, mb: 1.5 }}
                      >
                        {t("请求信息")}
                      </Typography>
                      <Divider sx={{ mb: 1.75 }} />
                      <Box
                        sx={{
                          display: "grid",
                          gridTemplateColumns: {
                            xs: "1fr",
                            sm: "repeat(2, minmax(0, 1fr))",
                          },
                          columnGap: 3,
                          rowGap: 1.75,
                        }}
                      >
                        {detailFields.map((field) => (
                          <Box
                            key={field.label}
                            sx={{
                              minWidth: 0,
                              "&:hover [data-copy-field='true'], &:focus-within [data-copy-field='true']":
                                { opacity: 1 },
                            }}
                          >
                            <Stack
                              direction="row"
                              sx={{ alignItems: "center", gap: 0.5, mb: 0.25 }}
                            >
                              <Typography
                                variant="caption"
                                color="text.secondary"
                                sx={{ fontSize: 11.5 }}
                              >
                                {field.label}
                              </Typography>
                              {field.help ? (
                                <Tooltip title={field.help}>
                                  <HelpOutlineOutlined
                                    sx={{
                                      fontSize: 13,
                                      color: "text.disabled",
                                      cursor: "help",
                                    }}
                                  />
                                </Tooltip>
                              ) : null}
                            </Stack>
                            <Box
                              sx={{
                                display: "inline-flex",
                                alignItems: "center",
                                gap: 0.5,
                                maxWidth: "100%",
                                minWidth: 0,
                              }}
                            >
                              <Typography
                                component="span"
                                variant="body2"
                                title={field.value}
                                sx={{
                                  fontSize: 13,
                                  fontWeight: 500,
                                  color: "text.primary",
                                  fontFamily: field.mono
                                    ? "ui-monospace, SFMono-Regular, Consolas, monospace"
                                    : undefined,
                                  overflow: "hidden",
                                  textOverflow: "ellipsis",
                                  whiteSpace: "nowrap",
                                }}
                              >
                                {field.value}
                              </Typography>
                              {field.copyValue && field.copyLabel ? (
                                <Tooltip
                                  title={t("复制 {{label}}", {
                                    label: t(field.copyLabel),
                                  })}
                                >
                                  <IconButton
                                    type="button"
                                    size="small"
                                    data-copy-field="true"
                                    onClick={() =>
                                      void copyField(
                                        field.copyValue!,
                                        field.copyLabel!,
                                      )
                                    }
                                    aria-label={t("复制 {{label}}", {
                                      label: field.copyLabel,
                                    })}
                                    sx={{
                                      p: 0.25,
                                      color: "text.secondary",
                                      opacity: 0.5,
                                      transition: "opacity 120ms ease",
                                      "& .MuiSvgIcon-root": { fontSize: 13 },
                                    }}
                                  >
                                    <Copy fontSize="small" aria-hidden="true" />
                                  </IconButton>
                                </Tooltip>
                              ) : null}
                            </Box>
                          </Box>
                        ))}
                      </Box>
                    </Paper>

                    {row.routing_trace ? (
                      <Accordion disableGutters>
                        <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                          {t(
                            "尝试 {{count}} 次 · 上限 {{limit}} 次 · 重试等待 {{delay}}",
                            {
                              count:
                                row.routing_trace.attempts_sent ??
                                row.routing_trace.attempts.length,
                              limit: row.routing_trace.attempt_limit ?? "—",
                              delay: formatMaybeMs(
                                row.routing_trace.backoff_ms ?? null,
                              ),
                            },
                          )}
                        </AccordionSummary>
                        <AccordionDetails>
                          <Box
                            sx={{
                              display: "flex",
                              alignItems: "center",
                              justifyContent: "space-between",
                              gap: "0.75rem",
                              padding: "1rem",
                              paddingBottom: "0.75rem",
                            }}
                          >
                            <Typography
                              sx={{
                                fontSize: "0.875rem",
                                lineHeight: "calc(1.25 / 0.875)",
                                fontWeight: "600",
                                letterSpacing: "0em",
                                color: "var(--mui-palette-text-primary)",
                              }}
                              component="div"
                            >
                              {t("路由决策")}
                            </Typography>
                            <Box
                              sx={{
                                fontSize: "0.75rem",
                                color: "var(--mui-palette-text-secondary)",
                              }}
                              component="span"
                            >
                              {t("{{count}} 次 Provider 切换", {
                                count: row.routing_trace.provider_switches,
                              })}
                            </Box>
                          </Box>
                          <CardContent
                            sx={{
                              borderTopStyle: "solid",
                              borderTopWidth: "1px",
                              borderColor:
                                "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                              padding: "0",
                            }}
                          >
                            <Box
                              sx={{
                                display: "grid",
                                gap: "0.375rem",
                                borderBottomStyle: "solid",
                                borderBottomWidth: "1px",
                                borderColor:
                                  "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                                paddingInline: "1rem",
                                paddingBlock: "0.75rem",
                                fontSize: "0.75rem",
                                color: "var(--mui-palette-text-secondary)",
                                "@media (width >= 48rem)": {
                                  gridTemplateColumns:
                                    "repeat(2, minmax(0, 1fr))",
                                },
                              }}
                            >
                              <Box>
                                {row.routing_trace.authorized_provider_ids
                                  ? t("允许使用的上游：{{upstreams}}", {
                                      upstreams:
                                        row.routing_trace.authorized_provider_ids
                                          .map(
                                            (id) =>
                                              providerNameMap.get(id) ??
                                              `#${id}`,
                                          )
                                          .join(", ") || "—",
                                    })
                                  : t("授权组：{{groups}}", {
                                      groups:
                                        row.routing_trace.authorized_groups
                                          .map((group) => group.name)
                                          .join(", ") || "—",
                                    })}
                              </Box>
                              {row.routing_trace.model_route ? (
                                <Box>
                                  {t("模型路由")}：
                                  {row.routing_trace.model_route.model_name ===
                                  "*"
                                    ? t("默认路由")
                                    : row.routing_trace.model_route
                                        .model_name}{" "}
                                  ·{" "}
                                  {t(
                                    row.routing_trace.model_route.mode ===
                                      "weighted"
                                      ? "按权重"
                                      : row.routing_trace.model_route.mode ===
                                          "round_robin"
                                        ? "按轮询"
                                        : "按顺序",
                                  )}
                                  {row.routing_trace.model_route.model_fallback
                                    ? ` · ${t("跨模型自动回退")}`
                                    : ""}
                                </Box>
                              ) : null}
                              <Box>
                                {row.routing_trace.affinity
                                  ? t("亲和：{{state}} · {{hash}}", {
                                      state: row.routing_trace.affinity.hit
                                        ? "命中"
                                        : "新建",
                                      hash: row.routing_trace.affinity.hash,
                                    })
                                  : t("亲和：无会话标识")}
                              </Box>
                              {row.routing_trace.affinity ? (
                                <Box
                                  sx={{
                                    "@media (width >= 48rem)": {
                                      gridColumn: "span 2 / span 2",
                                    },
                                  }}
                                >
                                  {t(
                                    "完整目标：Provider #{{provider}} · Endpoint #{{endpoint}} · Key #{{key}}",
                                    {
                                      provider:
                                        row.routing_trace.affinity
                                          .bound_provider_id ?? "—",
                                      endpoint:
                                        row.routing_trace.affinity
                                          .bound_endpoint_id ?? "—",
                                      key:
                                        row.routing_trace.affinity
                                          .bound_upstream_key_id ?? "—",
                                    },
                                  )}
                                </Box>
                              ) : null}
                              {row.routing_trace.encrypted_content_recovery &&
                              (row.routing_trace.encrypted_content_recovery
                                .retries > 0 ||
                                row.routing_trace.encrypted_content_recovery
                                  .filtered_items > 0) ? (
                                <Box
                                  sx={{
                                    "@media (width >= 48rem)": {
                                      gridColumn: "span 2 / span 2",
                                    },
                                  }}
                                >
                                  {t(
                                    "加密内容恢复：重试 {{retries}} 次 · 清理 {{stripped}} 项 · 过滤旧密文 {{filtered}} 项",
                                    {
                                      retries:
                                        row.routing_trace
                                          .encrypted_content_recovery.retries,
                                      stripped:
                                        row.routing_trace
                                          .encrypted_content_recovery
                                          .stripped_items,
                                      filtered:
                                        row.routing_trace
                                          .encrypted_content_recovery
                                          .filtered_items,
                                    },
                                  )}
                                </Box>
                              ) : null}
                              {row.routing_trace.conversion ? (
                                <Box
                                  sx={{
                                    "@media (width >= 48rem)": {
                                      gridColumn: "span 2 / span 2",
                                    },
                                  }}
                                >
                                  {formatRequestPath(
                                    row.routing_trace.conversion
                                      .client_api_format,
                                    row.routing_trace.conversion
                                      .upstream_api_format,
                                  )}
                                  {row.routing_trace.conversion.warnings
                                    .length > 0
                                    ? ` · ${t("转换警告")}：${row.routing_trace.conversion.warnings.join(", ")}`
                                    : ` · ${t("无转换警告")}`}
                                </Box>
                              ) : null}
                            </Box>
                            {routeCandidates.length > 0 ? (
                              <>
                                <Box
                                  sx={{
                                    display: "flex",
                                    alignItems: "center",
                                    justifyContent: "space-between",
                                    gap: "0.75rem",
                                    borderBottomStyle: "solid",
                                    borderBottomWidth: "1px",
                                    borderColor:
                                      "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                                    paddingInline: "1rem",
                                    paddingBlock: "0.625rem",
                                  }}
                                >
                                  <Typography
                                    sx={{
                                      fontSize: "0.875rem",
                                      lineHeight: "calc(1.25 / 0.875)",
                                      fontWeight: "500",
                                      color: "var(--mui-palette-text-primary)",
                                    }}
                                    component="div"
                                  >
                                    {t("候选 Provider")}
                                  </Typography>
                                  <Typography
                                    sx={{
                                      fontSize: "0.75rem",
                                      lineHeight: "calc(1 / 0.75)",
                                      color:
                                        "var(--mui-palette-text-secondary)",
                                    }}
                                    component="span"
                                  >
                                    {t("{{count}} 个候选", {
                                      count: routeCandidates.length,
                                    })}
                                  </Typography>
                                </Box>
                                <TableContainer
                                  sx={{ maxWidth: "100%", overflowX: "auto" }}
                                >
                                  <Table
                                    size="small"
                                    aria-label={t("候选 Provider")}
                                  >
                                    <TableHead>
                                      <TableRow>
                                        <TableCell>{t("上游")}</TableCell>
                                        <TableCell>{t("上游模型")}</TableCell>
                                        <TableCell>{t("协议计划")}</TableCell>
                                        <TableCell>{t("优先级")}</TableCell>
                                        <TableCell>{t("权重")}</TableCell>
                                        <TableCell sx={{ textAlign: "right" }}>
                                          {t("尝试预算")}
                                        </TableCell>
                                      </TableRow>
                                    </TableHead>
                                    <TableBody>
                                      {routeCandidates.map(
                                        (candidate, index) => (
                                          <TableRow
                                            key={`${candidate.provider_id}-${candidate.upstream_model ?? "model"}-${index}`}
                                          >
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {providerNameMap.get(
                                                candidate.provider_id,
                                              ) ?? `#${candidate.provider_id}`}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {candidate.upstream_model ?? "—"}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {formatRoutingProtocol(
                                                candidate.upstream_api_format,
                                                candidate.conversion_mode,
                                              )}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {candidate.priority}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {candidate.weight}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                textAlign: "right",
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {candidate.attempt_budget}
                                            </TableCell>
                                          </TableRow>
                                        ),
                                      )}
                                    </TableBody>
                                  </Table>
                                </TableContainer>
                              </>
                            ) : null}

                            {routeRejections.length > 0 ? (
                              <>
                                <Box
                                  sx={{
                                    display: "flex",
                                    alignItems: "center",
                                    justifyContent: "space-between",
                                    gap: "0.75rem",
                                    borderBlockStyle: "solid",
                                    borderBlockWidth: "1px",
                                    borderColor:
                                      "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                                    paddingInline: "1rem",
                                    paddingBlock: "0.625rem",
                                  }}
                                >
                                  <Typography
                                    sx={{
                                      fontSize: "0.875rem",
                                      lineHeight: "calc(1.25 / 0.875)",
                                      fontWeight: "500",
                                      color: "var(--mui-palette-text-primary)",
                                    }}
                                    component="div"
                                  >
                                    {t("排除原因")}
                                  </Typography>
                                  <Typography
                                    sx={{
                                      fontSize: "0.75rem",
                                      lineHeight: "calc(1 / 0.75)",
                                      color:
                                        "var(--mui-palette-text-secondary)",
                                    }}
                                    component="span"
                                  >
                                    {t("{{count}} 个排除", {
                                      count: routeRejections.length,
                                    })}
                                  </Typography>
                                </Box>
                                <TableContainer
                                  sx={{ maxWidth: "100%", overflowX: "auto" }}
                                >
                                  <Table
                                    size="small"
                                    aria-label={t("排除原因")}
                                  >
                                    <TableHead>
                                      <TableRow>
                                        <TableCell>{t("上游")}</TableCell>
                                        <TableCell>{t("上游模型")}</TableCell>
                                        <TableCell>{t("阶段")}</TableCell>
                                        <TableCell>{t("原因码")}</TableCell>
                                        <TableCell>{t("说明")}</TableCell>
                                      </TableRow>
                                    </TableHead>
                                    <TableBody>
                                      {routeRejections.map(
                                        (rejection, index) => (
                                          <TableRow
                                            key={`${rejection.provider_id ?? "gateway"}-${rejection.code}-${index}`}
                                          >
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {rejection.provider_id === null
                                                ? t("网关")
                                                : (providerNameMap.get(
                                                    rejection.provider_id,
                                                  ) ??
                                                  `#${rejection.provider_id}`)}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {rejection.upstream_model}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                              }}
                                            >
                                              {rejection.stage}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                                color:
                                                  "var(--mui-palette-text-primary)",
                                              }}
                                            >
                                              {rejection.code}
                                            </TableCell>
                                            <TableCell
                                              sx={{
                                                minWidth: "18rem",
                                                fontSize: "0.75rem",
                                                lineHeight: "calc(1 / 0.75)",
                                                color:
                                                  "var(--mui-palette-text-secondary)",
                                              }}
                                            >
                                              {rejection.message}
                                            </TableCell>
                                          </TableRow>
                                        ),
                                      )}
                                    </TableBody>
                                  </Table>
                                </TableContainer>
                              </>
                            ) : null}

                            <Box
                              sx={{
                                display: "flex",
                                alignItems: "center",
                                justifyContent: "space-between",
                                gap: "0.75rem",
                                borderBlockStyle: "solid",
                                borderBlockWidth: "1px",
                                borderColor:
                                  "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                                paddingInline: "1rem",
                                paddingBlock: "0.625rem",
                              }}
                            >
                              <Typography
                                sx={{
                                  fontSize: "0.875rem",
                                  lineHeight: "calc(1.25 / 0.875)",
                                  fontWeight: "500",
                                  color: "var(--mui-palette-text-primary)",
                                }}
                                component="div"
                              >
                                {t("尝试记录")}
                              </Typography>
                              <Typography
                                sx={{
                                  fontSize: "0.75rem",
                                  lineHeight: "calc(1 / 0.75)",
                                  color: "var(--mui-palette-text-secondary)",
                                }}
                                component="span"
                              >
                                {t("{{count}} 次尝试", {
                                  count:
                                    row.routing_trace.attempts_sent ??
                                    row.routing_trace.attempts.length,
                                })}
                              </Typography>
                            </Box>
                            <TableContainer
                              sx={{ maxWidth: "100%", overflowX: "auto" }}
                            >
                              <Table size="small" aria-label={t("尝试记录")}>
                                <TableHead>
                                  <TableRow>
                                    <TableCell>{t("序号")}</TableCell>
                                    <TableCell>{t("上游")}</TableCell>
                                    <TableCell>{t("目标 / 密钥")}</TableCell>
                                    <TableCell>{t("协议计划")}</TableCell>
                                    <TableCell>{t("结果")}</TableCell>
                                    <TableCell sx={{ textAlign: "right" }}>
                                      {t("耗时")}
                                    </TableCell>
                                  </TableRow>
                                </TableHead>
                                <TableBody>
                                  {row.routing_trace.attempts.length > 0 ? (
                                    row.routing_trace.attempts.map(
                                      (attempt, index) => (
                                        <TableRow
                                          key={`${attempt.provider_id}-${attempt.endpoint_id}-${attempt.upstream_key_id}-${index}`}
                                        >
                                          <TableCell
                                            sx={{
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            {index + 1}
                                          </TableCell>
                                          <TableCell
                                            sx={{
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            {(() => {
                                              const providerName =
                                                providerNameMap.get(
                                                  attempt.provider_id,
                                                ) ?? `#${attempt.provider_id}`;
                                              return attempt.upstream_model
                                                ? `${providerName} → ${attempt.upstream_model}`
                                                : providerName;
                                            })()}
                                          </TableCell>
                                          <TableCell
                                            sx={{
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            #{attempt.endpoint_id} / #
                                            {attempt.upstream_key_id}
                                          </TableCell>
                                          <TableCell
                                            sx={{
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            {formatRoutingProtocol(
                                              attempt.upstream_api_format,
                                              attempt.conversion_mode,
                                            )}
                                          </TableCell>
                                          <TableCell
                                            sx={{
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            {attempt.status ?? "—"}{" "}
                                            {attempt.error_type ?? ""}
                                          </TableCell>
                                          <TableCell
                                            sx={{
                                              textAlign: "right",
                                              fontSize: "0.75rem",
                                              lineHeight: "calc(1 / 0.75)",
                                            }}
                                          >
                                            {formatMaybeMs(attempt.duration_ms)}
                                          </TableCell>
                                        </TableRow>
                                      ),
                                    )
                                  ) : (
                                    <TableRow>
                                      <TableCell
                                        sx={{
                                          paddingBlock: "1rem",
                                          textAlign: "center",
                                          fontSize: "0.875rem",
                                          color:
                                            "var(--mui-palette-text-secondary)",
                                        }}
                                        colSpan={6}
                                      >
                                        {t("未发起上游尝试")}
                                      </TableCell>
                                    </TableRow>
                                  )}
                                </TableBody>
                              </Table>
                            </TableContainer>
                          </CardContent>
                        </AccordionDetails>
                      </Accordion>
                    ) : null}

                    <Paper
                      variant="outlined"
                      sx={{ px: 2.25, py: 2, borderRadius: 2 }}
                    >
                      <Typography
                        component="div"
                        variant="subtitle1"
                        sx={{ fontSize: 13.5, fontWeight: 600, mb: 1.5 }}
                      >
                        {t("用量信息")}
                      </Typography>
                      <Divider sx={{ mb: 1.75 }} />
                      <Box
                        sx={{
                          display: "grid",
                          gridTemplateColumns: {
                            xs: "repeat(2, minmax(0, 1fr))",
                            sm: "repeat(3, minmax(0, 1fr))",
                          },
                          columnGap: 3,
                          rowGap: 1.75,
                        }}
                      >
                        {(
                          [
                            {
                              label: t("总用量"),
                              value: row.usage_observed
                                ? formatCompactInteger(totalTokens(row))
                                : "—",
                              rawValue: row.usage_observed
                                ? String(totalTokens(row))
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(totalTokens(row))
                                : undefined,
                              copyLabel: "总用量",
                            },
                            {
                              label: t("输入用量"),
                              value: row.usage_observed
                                ? formatCompactInteger(row.input_tokens)
                                : "—",
                              rawValue: row.usage_observed
                                ? String(row.input_tokens)
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(row.input_tokens)
                                : undefined,
                              copyLabel: "输入用量",
                            },
                            {
                              label: t("输出用量"),
                              value: row.usage_observed
                                ? formatCompactInteger(row.output_tokens)
                                : "—",
                              rawValue: row.usage_observed
                                ? String(row.output_tokens)
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(row.output_tokens)
                                : undefined,
                              copyLabel: "输出用量",
                            },
                            {
                              label: t("可见输出"),
                              value: row.usage_observed
                                ? formatCompactInteger(visibleOutputTokens(row))
                                : "—",
                              rawValue: row.usage_observed
                                ? String(visibleOutputTokens(row))
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(visibleOutputTokens(row))
                                : undefined,
                              copyLabel: "可见输出",
                            },
                            {
                              label: t("思考用量"),
                              value: row.usage_observed
                                ? formatCompactInteger(
                                    row.reasoning_output_tokens,
                                  )
                                : "—",
                              rawValue: row.usage_observed
                                ? String(row.reasoning_output_tokens)
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(row.reasoning_output_tokens)
                                : undefined,
                              copyLabel: "思考用量",
                            },
                            {
                              label: t("缓存读取"),
                              value: row.usage_observed
                                ? formatCompactInteger(
                                    row.cache_read_input_tokens,
                                  )
                                : "—",
                              rawValue: row.usage_observed
                                ? String(row.cache_read_input_tokens)
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(row.cache_read_input_tokens)
                                : undefined,
                              copyLabel: "缓存读取",
                            },
                            {
                              label: t("缓存写入"),
                              value: row.usage_observed
                                ? formatCompactInteger(
                                    row.cache_creation_input_tokens,
                                  )
                                : "—",
                              rawValue: row.usage_observed
                                ? String(row.cache_creation_input_tokens)
                                : undefined,
                              copyValue: row.usage_observed
                                ? String(row.cache_creation_input_tokens)
                                : undefined,
                              copyLabel: "缓存写入",
                            },
                            {
                              label: t("用量状态"),
                              value: t(
                                row.usage_observed
                                  ? "已返回用量"
                                  : "未返回用量",
                              ),
                            },
                            {
                              label: t("成本"),
                              value: pricingValue,
                              rawValue:
                                pricing.status === "priced"
                                  ? `$${pricing.totalUsd.toFixed()}`
                                  : undefined,
                              copyValue:
                                pricing.status === "priced"
                                  ? pricing.totalUsd.toFixed()
                                  : undefined,
                              copyLabel: "成本",
                            },
                            {
                              label: t("定价状态"),
                              value:
                                pricing.status === "priced"
                                  ? t("已定价")
                                  : (pricingReason ?? t("未定价")),
                            },
                            ...(row.pricing
                              ? [
                                  {
                                    label: t("价格版本"),
                                    value: `#${row.pricing.price_version_id}`,
                                  },
                                  ...(row.pricing.tier_index !== null &&
                                  row.pricing.tier_index !== undefined
                                    ? [
                                        {
                                          label: t("价格层级"),
                                          value: String(row.pricing.tier_index),
                                        },
                                      ]
                                    : []),
                                ]
                              : []),
                          ] satisfies Array<{
                            label: string;
                            value: string;
                            rawValue?: string;
                            copyValue?: string;
                            copyLabel?: string;
                          }>
                        ).map((field) => (
                          <Box
                            key={field.label}
                            sx={{
                              minWidth: 0,
                              "&:hover [data-copy-field='true'], &:focus-within [data-copy-field='true']":
                                { opacity: 1 },
                            }}
                          >
                            <Typography
                              variant="caption"
                              color="text.secondary"
                              sx={{ display: "block", fontSize: 11.5, mb: 0.25 }}
                            >
                              {field.label}
                            </Typography>
                            <Box
                              sx={{
                                display: "inline-flex",
                                alignItems: "center",
                                gap: 0.5,
                                maxWidth: "100%",
                                minWidth: 0,
                              }}
                            >
                              <Typography
                                component="span"
                                variant="body2"
                                title={field.rawValue ?? field.value}
                                sx={{
                                  fontSize: 13,
                                  fontWeight: 500,
                                  color: "text.primary",
                                  overflow: "hidden",
                                  textOverflow: "ellipsis",
                                  whiteSpace: "nowrap",
                                }}
                              >
                                {field.value}
                              </Typography>
                              {field.copyValue !== undefined &&
                              field.copyLabel ? (
                                <Tooltip
                                  title={t("复制 {{label}}", {
                                    label: t(field.copyLabel),
                                  })}
                                >
                                  <IconButton
                                    type="button"
                                    size="small"
                                    data-copy-field="true"
                                    onClick={() =>
                                      void copyField(
                                        field.copyValue!,
                                        field.copyLabel!,
                                      )
                                    }
                                    aria-label={t("复制 {{label}}", {
                                      label: t(field.copyLabel),
                                    })}
                                    sx={{
                                      p: 0.25,
                                      color: "text.secondary",
                                      opacity: 0.5,
                                      transition: "opacity 120ms ease",
                                      "& .MuiSvgIcon-root": { fontSize: 13 },
                                    }}
                                  >
                                    <Copy fontSize="small" aria-hidden="true" />
                                  </IconButton>
                                </Tooltip>
                              ) : null}
                            </Box>
                          </Box>
                        ))}
                      </Box>
                    </Paper>
                  </Box>
                );
              })(selected)
            : null}
        </Box>
      </Drawer>
    </Box>
  );
}
function LogColumnValue(props: {
  id: LogColumnId;
  row: RequestLogRow;
  providerNameMap: Map<number, string>;
  endpointNameMap: Map<number, string>;
  apiKeyNameMap: Map<number, string>;
}) {
  const { t } = useI18n();
  const { id, row } = props;
  const status = rowStatus(row);
  switch (id) {
    case "time":
      return (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            },
          }}
          title={formatDateTime(row.time_ms)}
        >
          {formatDateTime(row.time_ms)}
        </Box>
      );
    case "service_tier":
      return (
        <Box
          sx={{
            fontSize: "0.75rem",
            lineHeight: "calc(1 / 0.75)",
          }}
        >
          {formatServiceTier(row.service_tier)}
        </Box>
      );
    case "model":
      return (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{ maxWidth: "260px", overflowWrap: "break-word" },
          }}
          title={formatModelName(row.model)}
        >
          <Box component="span" sx={{ display: "block", fontWeight: 500 }}>
            {isWsSession(row) ? t("WS 会话") : formatModelName(row.model)}
          </Box>
          {row.upstream_reasoning_effort ? (
            <Typography
              component="span"
              variant="caption"
              sx={{
                display: "block",
                color: "text.secondary",
                whiteSpace: "nowrap",
              }}
            >
              {t("思考级别")} · {row.upstream_reasoning_effort}
            </Typography>
          ) : null}
          {row.provider_id ? (
            <Box
              component="span"
              title={
                props.providerNameMap.get(row.provider_id) ??
                `#${row.provider_id}`
              }
              sx={{
                display: "block",
                maxWidth: "100%",
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
                fontSize: 11,
                color: "text.secondary",
                mt: "2px",
              }}
            >
              {props.providerNameMap.get(row.provider_id) ??
                `#${row.provider_id}`}
            </Box>
          ) : null}
        </Box>
      );
    case "request_path":
      return (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{ whiteSpace: "nowrap" },
          }}
        >
          {formatRequestPath(row.api_format, row.upstream_api_format)}
        </Box>
      );
    case "status": {
      const chip = (
        <Chip
          sx={{ height: 20, fontSize: 11, fontWeight: 500 }}
          color={
            (
              {
                normal: "success",
                warning: "warning",
                error: "error",
              } as const
            )[status.tone]
          }
          label={status.label}
        />
      );
      return status.tooltip ? (
        <Tooltip describeChild title={status.tooltip}>
          <Box component="span" tabIndex={0} sx={{ display: "inline-flex" }}>
            {chip}
          </Box>
        </Tooltip>
      ) : (
        chip
      );
    }
    case "duration":
      return (
        <Box
          sx={{
            fontSize: "0.75rem",
            lineHeight: "calc(1 / 0.75)",
            whiteSpace: "nowrap",
          }}
        >
          <Box component="span" sx={{ display: "block", fontVariantNumeric: "tabular-nums" }}>
            {formatMaybeMs(primaryLatency(row))}
          </Box>
          <Typography variant="caption" component="span" sx={{ display: "block", color: "text.secondary" }} title={t(OUTPUT_RATE_HELP)}>
            {formatOutputRate(row)}
          </Typography>
          {row.t_first_token_ms != null ? (
            <Box component="span" sx={{ display: "block", fontSize: 11, color: "text.secondary", mt: "2px" }}>
              TTFT {formatTtft(row)}
            </Box>
          ) : null}
        </Box>
      );
    case "total_tokens":
      return row.usage_observed ? (
        <UsageBreakdown row={row} />
      ) : (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{ color: "var(--mui-palette-text-secondary)" },
          }}
        >
          {t("未返回用量")}
        </Box>
      );
    case "api_key": {
      const name =
        props.apiKeyNameMap.get(row.api_key_id) ?? `#${row.api_key_id}`;
      return (
        <Box
          title={name}
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              display: "block",
              maxWidth: 220,
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
              color: "var(--mui-palette-text-secondary)",
            },
          }}
        >
          {name}
        </Box>
      );
    }
    case "provider": {
      const name = row.provider_id
        ? (props.providerNameMap.get(row.provider_id) ??
          `#${row.provider_id}`)
        : "—";
      return (
        <Box
          title={name}
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              display: "block",
              maxWidth: 220,
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            },
          }}
        >
          {name}
        </Box>
      );
    }
    case "endpoint": {
      const name = row.endpoint_id
        ? (props.endpointNameMap.get(row.endpoint_id) ??
          `#${row.endpoint_id}`)
        : "—";
      return (
        <Box
          title={name}
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              display: "block",
              maxWidth: 220,
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            },
          }}
        >
          {name}
        </Box>
      );
    }
    case "transport":
      return (
        <Chip
          color={
            (
              {
                normal: "success",
                warning: "warning",
                error: "error",
                disabled: "default",
                draft: "default",
                archived: "default",
              } as const
            )[transportTone(row)]
          }
          label={t(transportLabel(row))}
        />
      );
    case "first_byte":
      return (
        <Box
          sx={{
            fontSize: "0.75rem",
            lineHeight: "calc(1 / 0.75)",
          }}
        >
          {formatMaybeMs(row.t_first_byte_ms)}
        </Box>
      );
    case "ttft":
      return <Tooltip title={ttftHelp(row)}><Box component="span" tabIndex={0} sx={{ whiteSpace: "nowrap" }}>{formatTtft(row)}</Box></Tooltip>;
    case "output_rate":
      return <Tooltip title={t(OUTPUT_RATE_HELP)}><Box component="span" tabIndex={0}>{formatOutputRate(row)}</Box></Tooltip>;
    case "reasoning_effort":
      return <Tooltip title={t("记录发送给上游的思考级别；未指定时不推断模型默认值。") }>
        <Box component="span" tabIndex={0}>{row.upstream_reasoning_effort ?? "—"}</Box>
      </Tooltip>;
    case "cost": {
      const pricing = calculateRequestPricing(
        row,
        row.usage_observed,
        row.pricing,
      );
      return (
        <Box
          sx={{
            fontSize: "0.75rem",
            lineHeight: "calc(1 / 0.75)",
          }}
        >
          {pricing.status === "priced" ? formatUsd(pricing.totalUsd) : "—"}
        </Box>
      );
    }
    case "request_id":
      return (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              maxWidth: "240px",
              overflow: "hidden",
              textOverflow: "ellipsis",
              whiteSpace: "nowrap",
            },
          }}
          title={row.id}
        >
          {row.id}
        </Box>
      );
    case "error_type":
      return (
        <Box
          sx={{
            ...{},
            ...{
              fontSize: "0.75rem",
              lineHeight: "calc(1 / 0.75)",
            },
            ...{
              wordBreak: "break-all",
              color: "var(--mui-palette-text-secondary)",
            },
          }}
        >
          {row.error_type ?? "—"}
        </Box>
      );
  }
}
function UsageBreakdown({ row }: { row: RequestLogRow }) {
  const { t } = useI18n();
  const cache = row.cache_read_input_tokens + row.cache_creation_input_tokens;
  const rate = cacheHitRate(row);
  const description = [
    [t("输入"), row.input_tokens],
    [t("输出"), row.output_tokens],
    [t("缓存读"), row.cache_read_input_tokens],
    [t("缓存写"), row.cache_creation_input_tokens],
    [t("思考（包含在输出中）"), row.reasoning_output_tokens],
  ]
    .map(([label, value]) => `${label}: ${value}`)
    .join(" · ") + (rate == null ? "" : ` · ${t("缓存率")}: ${formatCacheHitRate(row)}（${t(CACHE_HIT_RATE_HELP)}）`);
  const parts = [
    { key: "in", label: t("入"), value: row.input_tokens, color: "var(--mui-palette-primary-main)" },
    { key: "out", label: t("出"), value: row.output_tokens, color: "var(--mui-palette-success-main)" },
    { key: "cache", label: t("缓"), value: cache, color: "var(--mui-palette-warning-main)" },
  ];
  const total = parts.reduce((sum, part) => sum + part.value, 0);
  return (
    <Tooltip title={description}>
      <Box tabIndex={0} aria-label={description} sx={{ fontSize: 12, fontVariantNumeric: "tabular-nums", minWidth: 140 }}>
        <Box
          sx={{
            display: "flex",
            alignItems: "flex-start",
            justifyContent: "space-between",
            gap: 1,
            minWidth: 0,
          }}
        >
          <Box
            sx={{
              display: "flex",
              alignItems: "baseline",
              gap: 1,
              flexWrap: "wrap",
              minWidth: 0,
            }}
          >
            <Box component="span" sx={{ fontWeight: 600 }}>
              {formatCompactInteger(totalTokens(row))}
            </Box>
            <Box
              component="span"
              sx={{
                display: "inline-flex",
                gap: 1,
                fontSize: 11,
                color: "text.secondary",
                whiteSpace: "nowrap",
              }}
            >
              {parts.map((part) => (
                <Box component="span" key={part.key}>
                  {part.label} {formatCompactInteger(part.value)}
                </Box>
              ))}
            </Box>
          </Box>
          {rate == null ? null : (
            <Chip
              size="small"
              variant="outlined"
              label={`${t("缓存")} ${formatCacheHitRate(row)}`}
              sx={{
                height: 20,
                flexShrink: 0,
                borderRadius: 999,
                fontSize: 10.5,
                fontVariantNumeric: "tabular-nums",
                bgcolor: "action.hover",
                borderColor: "divider",
                color: "text.secondary",
                "& .MuiChip-label": { px: 0.75 },
              }}
            />
          )}
        </Box>
        <Box sx={{ mt: "4px", display: "flex", height: 3, borderRadius: 2, overflow: "hidden", bgcolor: "action.hover" }}>
          {total > 0
            ? parts.map((part) => (
                <Box key={part.key} sx={{ width: `${(part.value / total) * 100}%`, bgcolor: part.color }} />
              ))
            : null}
        </Box>
      </Box>
    </Tooltip>
  );
}

export function formatServiceTier(value: string | null | undefined): string {
  if (!value) return t("未确认");
  if (value === "fast" || value === "priority") return "Fast";
  if (value === "default") return "Standard";
  return value;
}
