import { getIntlLocale, t } from "@/lib/i18n";

interface FormatterBundle {
  integer: Intl.NumberFormat;
  decimal: Intl.NumberFormat;
  dateTime: Intl.DateTimeFormat;
}

const formatterCache = new Map<string, FormatterBundle>();

function getFormatters() {
  const locale = getIntlLocale();
  const cached = formatterCache.get(locale);
  if (cached) return cached;

  const bundle: FormatterBundle = {
    integer: new Intl.NumberFormat(locale, { maximumFractionDigits: 0 }),
    decimal: new Intl.NumberFormat(locale, {
      minimumFractionDigits: 0,
      maximumFractionDigits: 2,
    }),
    dateTime: new Intl.DateTimeFormat(locale, {
      month: "short",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    }),
  };

  formatterCache.set(locale, bundle);
  return bundle;
}

export function formatCompactInteger(value: number): string {
  const { integer, decimal } = getFormatters();
  if (Math.abs(value) >= 1_000_000_000) {
    return `${decimal.format(value / 1_000_000_000)}B`;
  }
  if (Math.abs(value) >= 1_000_000) {
    return `${decimal.format(value / 1_000_000)}M`;
  }
  if (Math.abs(value) >= 1_000) {
    return `${decimal.format(value / 1_000)}k`;
  }
  return integer.format(value);
}

export function formatMs(value: number): string {
  const { decimal, integer } = getFormatters();
  if (value >= 1000) {
    return `${decimal.format(value / 1000)}s`;
  }
  return `${integer.format(value)}ms`;
}

export function formatBytes(value: number): string {
  const { decimal, integer } = getFormatters();
  const units = ["B", "KB", "MB", "GB", "TB"];
  let current = value;
  let unitIndex = 0;
  while (Math.abs(current) >= 1024 && unitIndex < units.length - 1) {
    current /= 1024;
    unitIndex += 1;
  }
  const formatter = unitIndex === 0 ? integer : decimal;
  return `${formatter.format(current)} ${units[unitIndex]}`;
}

export function formatDate(date: Date): string {
  return date.toISOString().slice(0, 10);
}

export function formatDateKey(date: Date): string {
  const year = date.getUTCFullYear();
  const month = `${date.getUTCMonth() + 1}`.padStart(2, "0");
  const day = `${date.getUTCDate()}`.padStart(2, "0");
  return `${year}${month}${day}`;
}

export function formatDateTime(timestampMs: number): string {
  return getFormatters().dateTime.format(new Date(timestampMs));
}

export function formatDateTimeLocalInput(
  timestampMs: number | null | undefined,
): string {
  if (!timestampMs) return "";
  const date = new Date(timestampMs);
  const year = date.getFullYear();
  const month = `${date.getMonth() + 1}`.padStart(2, "0");
  const day = `${date.getDate()}`.padStart(2, "0");
  const hour = `${date.getHours()}`.padStart(2, "0");
  const minute = `${date.getMinutes()}`.padStart(2, "0");
  return `${year}-${month}-${day}T${hour}:${minute}`;
}

export function parseDateTimeLocalInput(value: string): number | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const timestamp = new Date(trimmed).getTime();
  return Number.isFinite(timestamp) ? timestamp : null;
}

export function formatVersionLabel(value: string | null | undefined): string {
  const trimmed = value?.trim();
  if (!trimmed || trimmed === "unknown") return "—";
  if (trimmed.startsWith("v") || trimmed === "dev" || trimmed === "manual")
    return trimmed;
  if (/^\d+\.\d+/.test(trimmed)) return `v${trimmed}`;
  return trimmed;
}

export function formatCommitShort(value: string | null | undefined): string {
  const trimmed = value?.trim();
  if (!trimmed || trimmed === "unknown") return "—";
  return trimmed.slice(0, 7);
}

export function formatModelName(value: string | null | undefined): string {
  const trimmed = value?.trim();
  return trimmed ? trimmed : t("未识别");
}

export const REQUEST_TYPE_OPTIONS = [
  { value: "chat_completions", endpoint: "v1/chat/completions" },
  { value: "responses", endpoint: "v1/responses" },
  { value: "messages", endpoint: "v1/messages" },
  { value: "gemini", endpoint: "v1beta/generateContent" },
] as const;

const requestTypeEndpointMap = new Map<string, string>(
  REQUEST_TYPE_OPTIONS.map(({ value, endpoint }) => [value, endpoint]),
);

export function formatRequestType(value: string | null | undefined): string {
  return value ? (requestTypeEndpointMap.get(value) ?? "—") : "—";
}

export function formatRequestPath(
  clientApiFormat: string | null | undefined,
  upstreamApiFormat: string | null | undefined,
): string {
  const client = formatRequestType(clientApiFormat);
  const upstream = formatRequestType(upstreamApiFormat ?? clientApiFormat);
  return upstream !== client && upstream !== "—" && client !== "—"
    ? `${upstream} → ${client}`
    : client;
}

export function formatRoutingStrategy(
  value: string | null | undefined,
): string {
  if (value === "weighted") return t("加权");
  if (value === "priority") return t("优先级策略");
  const trimmed = value?.trim();
  return trimmed ? trimmed : "—";
}

/** 额度剩余量低于 20% 时显示错误色，低于 50% 时显示警告色。 */
export function quotaTextColor(remaining: number) {
  return remaining >= 50
    ? "text.primary"
    : remaining >= 20
      ? "warning.main"
      : "error.main";
}

export function formatDisplayedRows({
  from,
  to,
  count,
}: {
  from: number;
  to: number;
  count: number;
}): string {
  if (count === -1) {
    return t("第 {{from}}–{{to}} 条", { from, to });
  }
  return t("第 {{from}}–{{to}} 条，共 {{count}} 条", { from, to, count });
}
