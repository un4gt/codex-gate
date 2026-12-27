import { usePageHeaderSlot } from "@/App";
import Plus from "@mui/icons-material/AddOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import Copy from "@mui/icons-material/ContentCopyOutlined";
import Trash2 from "@mui/icons-material/DeleteOutlined";
import Power from "@mui/icons-material/PowerSettingsNewOutlined";
import TerminalOutlined from "@mui/icons-material/TerminalOutlined";
import Chip from "@mui/material/Chip";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogContentText from "@mui/material/DialogContentText";
import DialogTitle from "@mui/material/DialogTitle";
import Drawer from "@mui/material/Drawer";
import Grid from "@mui/material/Grid";
import IconButton from "@mui/material/IconButton";
import Stack from "@mui/material/Stack";
import Decimal from "decimal.js-light";
import { useId, useState, type FormEvent } from "react";

import { useI18n } from "@/lib/i18n";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import Checkbox from "@mui/material/Checkbox";
import FormControl from "@mui/material/FormControl";
import FormHelperText from "@mui/material/FormHelperText";
import InputLabel from "@mui/material/InputLabel";
import ListItemText from "@mui/material/ListItemText";
import MenuItem from "@mui/material/MenuItem";
import Select from "@mui/material/Select";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import Typography from "@mui/material/Typography";
import { createPortal } from "react-dom";
import { createApiKey,deleteApiKey,updateApiKey } from "../lib/api";
import { ClientQuickConnectPanel } from "./console/ClientQuickConnectPanel";
import {
formatCompactInteger,
formatDateTime,
formatDateTimeLocalInput,
parseDateTimeLocalInput,
} from "../lib/format";
import type {
ApiKeyLifetimeUsage,
ApiKeyPolicyLimits,
ApiKeyUsageLimit,
ApiKeyWindowSpend,
ApiKeyWorkspace,
ConnectionSettings,
CreateApiKeyInput,
CreatedApiKey,
ProviderWorkspace,
UpdateApiKeyInput,
} from "../lib/types";
interface ApiKeysPageProps {
  settings: ConnectionSettings;
  items: ApiKeyWorkspace[];
  providers: ProviderWorkspace[];
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
}
function readString(formData: FormData, key: string): string {
  return String(formData.get(key) ?? "").trim();
}
function readBool(formData: FormData, key: string): boolean {
  return formData.get(key) === "on";
}

const TOKENS_PER_MILLION = 1_000_000;

function formatMillions(tokens: number) {
  return `${(tokens / TOKENS_PER_MILLION).toLocaleString(undefined, { maximumFractionDigits: 6 })} M`;
}

function observedTokens(usage?: ApiKeyLifetimeUsage) {
  return usage && (usage.observed_requests > 0 || usage.total_tokens > 0)
    ? formatCompactInteger(usage.total_tokens)
    : "—";
}

function formatApiKeyCost(raw?: string | null) {
  if (raw == null || raw.trim() === "") return "—";
  try {
    const value = new Decimal(raw);
    if (value.isZero()) return "$0.00";
    if (value.isPositive() && value.lessThan("0.01")) return "< $0.01";
    return `$${Number(value.toFixed(2)).toLocaleString(undefined, {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    })}`;
  } catch {
    return `$${raw}`;
  }
}

function readUsageLimit(formData: FormData): ApiKeyUsageLimit | null | undefined {
  const kind = readString(formData, "usage_limit_kind");
  if (kind !== "tokens" && kind !== "cost_usd") return null;
  const amount = readString(formData, "usage_limit_amount");
  if (!/^(?:\d+\.?\d*|\.\d+)$/.test(amount) || !/[1-9]/.test(amount)) return undefined;
  if (kind === "cost_usd") return { kind, value: amount };
  const [whole, fractional = ""] = amount.split(".");
  const decimals = fractional.replace(/0+$/, "");
  const tokens = Number(`${whole || "0"}${decimals.padEnd(6, "0")}`);
  return decimals.length <= 6 && Number.isSafeInteger(tokens) ? { kind, value: tokens } : undefined;
}

function readOptionalPositiveUsd(formData: FormData, key: string): string | null | undefined {
  const raw = readString(formData, key);
  if (!raw) return null;
  if (!/^(?:\d+\.?\d*|\.\d+)$/.test(raw) || !/[1-9]/.test(raw)) return undefined;
  try {
    const dec = new Decimal(raw);
    if (dec.lte(0) || dec.gt(1_000_000)) return undefined;
    return raw;
  } catch {
    return undefined;
  }
}

function readOptionalPositiveInt(
  formData: FormData,
  key: string,
  max: number,
): number | null | undefined {
  const raw = readString(formData, key);
  if (!raw) return null;
  if (!/^\d+$/.test(raw)) return undefined;
  const parsed = Number(raw);
  if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > max) return undefined;
  return parsed;
}

function readPolicyLimits(formData: FormData): ApiKeyPolicyLimits | null | undefined {
  const cost_5h_usd = readOptionalPositiveUsd(formData, "policy_cost_5h_usd");
  const cost_daily_usd = readOptionalPositiveUsd(formData, "policy_cost_daily_usd");
  const cost_weekly_usd = readOptionalPositiveUsd(formData, "policy_cost_weekly_usd");
  const cost_monthly_usd = readOptionalPositiveUsd(formData, "policy_cost_monthly_usd");
  const rpm_limit = readOptionalPositiveInt(formData, "policy_rpm_limit", 100_000);
  const max_concurrency = readOptionalPositiveInt(formData, "policy_max_concurrency", 10_000);
  if (
    cost_5h_usd === undefined ||
    cost_daily_usd === undefined ||
    cost_weekly_usd === undefined ||
    cost_monthly_usd === undefined ||
    rpm_limit === undefined ||
    max_concurrency === undefined
  ) {
    return undefined;
  }
  if (
    cost_5h_usd === null &&
    cost_daily_usd === null &&
    cost_weekly_usd === null &&
    cost_monthly_usd === null &&
    rpm_limit === null &&
    max_concurrency === null
  ) {
    return null;
  }
  return {
    cost_5h_usd,
    cost_daily_usd,
    cost_weekly_usd,
    cost_monthly_usd,
    rpm_limit,
    max_concurrency,
  };
}

function formatPolicyTags(
  limits?: ApiKeyPolicyLimits | null,
  windowUsage?: ApiKeyWindowSpend,
  t?: (key: string, vars?: Record<string, string | number>) => string,
): string[] {
  const tr = t ?? ((s: string) => s);
  const tags: string[] = [];
  if (!limits) return tags;
  if (limits.cost_5h_usd) {
    tags.push(
      `5h ${formatApiKeyCost(windowUsage?.spend_5h_usd ?? "0")}/${formatApiKeyCost(limits.cost_5h_usd)}`,
    );
  }
  if (limits.cost_daily_usd) {
    tags.push(
      `${tr("日")} ${formatApiKeyCost(windowUsage?.spend_daily_usd ?? "0")}/${formatApiKeyCost(limits.cost_daily_usd)}`,
    );
  }
  if (limits.cost_weekly_usd) {
    tags.push(
      `${tr("周")} ${formatApiKeyCost(windowUsage?.spend_weekly_usd ?? "0")}/${formatApiKeyCost(limits.cost_weekly_usd)}`,
    );
  }
  if (limits.cost_monthly_usd) {
    tags.push(
      `${tr("月")} ${formatApiKeyCost(windowUsage?.spend_monthly_usd ?? "0")}/${formatApiKeyCost(limits.cost_monthly_usd)}`,
    );
  }
  if (limits.rpm_limit) {
    tags.push(`RPM ${limits.rpm_limit}`);
  }
  if (limits.max_concurrency) {
    tags.push(`${tr("并发")} ${limits.max_concurrency}`);
  }
  return tags;
}

function ApiKeyPolicyFields({ limits }: { limits?: ApiKeyPolicyLimits | null }) {
  const { t } = useI18n();
  return (
    <Box
      sx={{
        display: "flex",
        flexDirection: "column",
        gap: 1.25,
        p: 1.5,
        borderRadius: 2,
        border: 1,
        borderColor: "divider",
      }}
    >
      <Box>
        <Typography variant="subtitle2" sx={{ fontWeight: 600 }}>
          {t("周期额度与并发限流")}
        </Typography>
        <Typography variant="caption" color="text.secondary">
          {t(
            "可选；留空表示不限制。日/周/月费用按北京时间统计，超限返回 HTTP 429 与 Retry-After。",
          )}
        </Typography>
      </Box>
      <Grid container spacing={1.5}>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            name="policy_cost_5h_usd"
            label={t("5 小时费用上限 (USD)")}
            defaultValue={limits?.cost_5h_usd ?? ""}
            slotProps={{ htmlInput: { inputMode: "decimal" } }}
          />
        </Grid>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            name="policy_cost_daily_usd"
            label={t("日费用上限 (USD)")}
            defaultValue={limits?.cost_daily_usd ?? ""}
            slotProps={{ htmlInput: { inputMode: "decimal" } }}
          />
        </Grid>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            name="policy_cost_weekly_usd"
            label={t("周费用上限 (USD)")}
            defaultValue={limits?.cost_weekly_usd ?? ""}
            slotProps={{ htmlInput: { inputMode: "decimal" } }}
          />
        </Grid>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            name="policy_cost_monthly_usd"
            label={t("月费用上限 (USD)")}
            defaultValue={limits?.cost_monthly_usd ?? ""}
            slotProps={{ htmlInput: { inputMode: "decimal" } }}
          />
        </Grid>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            type="number"
            name="policy_rpm_limit"
            label={t("RPM 限流 (次/分钟)")}
            defaultValue={limits?.rpm_limit != null ? String(limits.rpm_limit) : ""}
            slotProps={{ htmlInput: { min: 1, max: 100000, step: 1 } }}
          />
        </Grid>
        <Grid size={{ xs: 12, sm: 6 }}>
          <TextField
            size="small"
            fullWidth
            type="number"
            name="policy_max_concurrency"
            label={t("最大并发数")}
            defaultValue={limits?.max_concurrency != null ? String(limits.max_concurrency) : ""}
            slotProps={{ htmlInput: { min: 1, max: 10000, step: 1 } }}
          />
        </Grid>
      </Grid>
    </Box>
  );
}

function ApiKeyLimitFields({ limit }: { limit?: ApiKeyUsageLimit | null }) {
  const { t } = useI18n();
  const [kind, setKind] = useState<ApiKeyUsageLimit["kind"] | "unlimited">(limit?.kind ?? "unlimited");
  const amount = limit?.kind === kind
    ? limit.kind === "tokens" ? String(limit.value / TOKENS_PER_MILLION) : limit.value
    : "";
  return (
    <Stack direction={{ xs: "column", sm: "row" }} spacing={2}>
      <TextField
        select fullWidth label={t("调用额度")} name="usage_limit_kind" value={kind}
        onChange={(event) => setKind(event.target.value as typeof kind)}
      >
        <MenuItem value="unlimited">{t("不限额度")}</MenuItem>
        <MenuItem value="tokens">{t("按 Token 限制")}</MenuItem>
        <MenuItem value="cost_usd">{t("按费用限制")}</MenuItem>
      </TextField>
      {kind !== "unlimited" && (
        <TextField
          key={kind} name="usage_limit_amount" required fullWidth
          label={t(kind === "tokens" ? "用量上限 (M)" : "费用上限 (USD)")}
          defaultValue={amount}
          slotProps={{ htmlInput: { inputMode: "decimal" } }}
          helperText={t(kind === "tokens" ? "1 M 等于 1,000,000 个 Token。" : "已计价的用量计入费用额度。")}
        />
      )}
    </Stack>
  );
}
function isExpiringSoon(expiresAtMs: number | null) {
  return (
    typeof expiresAtMs === "number" &&
    expiresAtMs > Date.now() &&
    expiresAtMs - Date.now() < 7 * 24 * 60 * 60 * 1000
  );
}
function keyStatus(item: ApiKeyWorkspace) {
  if (!item.apiKey.enabled)
    return {
      label: "停用",
      tone: "disabled" as const,
    };
  if (
    item.apiKey.expires_at_ms !== null &&
    item.apiKey.expires_at_ms <= Date.now()
  )
    return { label: "已过期", tone: "error" as const };
  if (item.apiKey.usage_limit_reached)
    return { label: "额度已用完", tone: "error" as const };
  if (isExpiringSoon(item.apiKey.expires_at_ms))
    return {
      label: "即将过期",
      tone: "warning" as const,
    };
  return {
    label: "启用",
    tone: "normal" as const,
  };
}
export function ApiKeysPage(props: ApiKeysPageProps) {
  const formId = useId();
  const { t } = useI18n();
  const headerSlot = usePageHeaderSlot();
  const [removeItem, setRemoveItem] = useState<ApiKeyWorkspace | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [created, setCreated] = useState<CreatedApiKey | null>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [quickConnectOpen, setQuickConnectOpen] = useState(false);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [createGroupIds, setCreateGroupIds] = useState<number[]>([]);
  const [editGroupIds, setEditGroupIds] = useState<number[]>([]);
  const selected =
    props.items.find((item) => item.apiKey.id === selectedId) ?? null;
  const openCreateDrawer = () => {
    setCreated(null);
    setFormError(null);
    setCreateGroupIds([]);
    setCreateOpen(true);
  };
  const openDetails = (item: ApiKeyWorkspace) => {
    setFormError(null);
    setSelectedId(item.apiKey.id);
    setEditGroupIds(item.apiKey.allowed_provider_ids ?? []);
  };
  const closeCreateDrawer = () => {
    setCreateOpen(false);
    setCreated(null);
  };
  const ensureLive = () => {
    if (!props.settings.adminToken.trim()) {
      props.onMessage("请先填写管理员口令。");
      return false;
    }
    return true;
  };
  const submitCreate = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!ensureLive()) return;
    const formData = new FormData(event.currentTarget);
    const limit = readUsageLimit(formData);
    if (limit === undefined) {
      setFormError(t("请输入大于零的额度。用量最多精确到 6 位小数。"));
      return;
    }
    const policyLimits = readPolicyLimits(formData);
    if (policyLimits === undefined) {
      setFormError(
        t("周期费用上限需大于 0 且不超过 1000000 USD；RPM 需为 1–100000，并发需为 1–10000。"),
      );
      return;
    }
    const payload: CreateApiKeyInput = {
      name: readString(formData, "name"),
      enabled: readBool(formData, "enabled"),
      log_enabled: readBool(formData, "log_enabled"),
      expires_at_ms: parseDateTimeLocalInput(
        readString(formData, "expires_at"),
      ),
      allowed_provider_ids: createGroupIds,
      usage_limit: limit,
      policy_limits: policyLimits,
    };
    if (!payload.name) {
      props.onMessage("密钥名称不能为空。");
      return;
    }
    setBusy("create");
    try {
      const result = await createApiKey(props.settings, payload);
      setCreated(result);
      await props.onRefresh(
        t("密钥 {{name}} 已创建。", {
          name: payload.name,
        }),
      );
    } catch (error) {
      setFormError(
        error instanceof Error ? error.message : "创建访问密钥失败。",
      );
    } finally {
      setBusy(null);
    }
  };
  const submitUpdate = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const current = selected;
    if (!current || !ensureLive()) return;
    const formData = new FormData(event.currentTarget);
    const limit = readUsageLimit(formData);
    if (limit === undefined) {
      setFormError(t("请输入大于零的额度。用量最多精确到 6 位小数。"));
      return;
    }
    const policyLimits = readPolicyLimits(formData);
    if (policyLimits === undefined) {
      setFormError(
        t("周期费用上限需大于 0 且不超过 1000000 USD；RPM 需为 1–100000，并发需为 1–10000。"),
      );
      return;
    }
    const payload: UpdateApiKeyInput = {
      name: readString(formData, "name"),
      enabled: readBool(formData, "enabled"),
      log_enabled: readBool(formData, "log_enabled"),
      expires_at_ms: parseDateTimeLocalInput(
        readString(formData, "expires_at"),
      ),
      allowed_provider_ids: editGroupIds,
      usage_limit: limit,
      policy_limits: policyLimits,
    };
    if (!payload.name) {
      props.onMessage("密钥名称不能为空。");
      return;
    }
    setBusy(`update-${current.apiKey.id}`);
    try {
      await updateApiKey(props.settings, current.apiKey.id, payload);
      await props.onRefresh(
        t("密钥 {{name}} 已更新。", {
          name: payload.name,
        }),
      );
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "更新密钥失败。");
    } finally {
      setBusy(null);
    }
  };
  const toggleEnabled = async (item: ApiKeyWorkspace, enabled: boolean) => {
    if (!ensureLive()) return;
    setBusy(`toggle-${item.apiKey.id}`);
    try {
      await updateApiKey(props.settings, item.apiKey.id, {
        enabled,
      });
      await props.onRefresh(
        t(enabled ? "密钥 {{name}} 已启用。" : "密钥 {{name}} 已停用。", {
          name: item.apiKey.name,
        }),
      );
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "更新状态失败。");
    } finally {
      setBusy(null);
    }
  };
  const handleDelete = async (item: ApiKeyWorkspace) => {
    if (!ensureLive()) return;
    setBusy(`delete-${item.apiKey.id}`);
    try {
      await deleteApiKey(props.settings, item.apiKey.id);
      setRemoveItem(null);
      setSelectedId((current) => (current === item.apiKey.id ? null : current));
      await props.onRefresh(
        t("密钥 {{name}} 已删除。", {
          name: item.apiKey.name,
        }),
      );
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "删除密钥失败。");
    } finally {
      setBusy(null);
    }
  };
  const stats = () => [
    {
      label: "密钥总数",
      value: formatCompactInteger(props.items.length),
      hint: "当前已创建的访问密钥",
    },
    {
      label: "启用中",
      value: formatCompactInteger(
        props.items.filter(
          (item) =>
            item.apiKey.enabled &&
            !item.apiKey.usage_limit_reached &&
            (item.apiKey.expires_at_ms === null ||
              item.apiKey.expires_at_ms > Date.now()),
        ).length,
      ),
      hint: "可立即发起请求",
    },
    {
      label: "即将过期",
      value: formatCompactInteger(
        props.items.filter((item) => isExpiringSoon(item.apiKey.expires_at_ms))
          .length,
      ),
      hint: "7 天内到期",
    },
    {
      label: "记录日志",
      value: formatCompactInteger(
        props.items.filter((item) => item.apiKey.log_enabled).length,
      ),
      hint: "开启请求元数据",
    },
  ];
  const headerActions = (
    <Stack direction="row" sx={{ alignItems: "center", gap: 1, flexWrap: "wrap" }}>
      <Button
        type="button"
        variant="outlined"
        onClick={() => setQuickConnectOpen(true)}
      >
        <TerminalOutlined fontSize="small" />
        {t("一键接入")}
      </Button>
      <Button type="button" variant="outlined" onClick={() => void props.onRefresh()}>
        {t("刷新")}
      </Button>
      <Button type="button" onClick={openCreateDrawer}>
        <Plus />
        {t("创建访问密钥")}
      </Button>
    </Stack>
  );
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}>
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

      <Grid container spacing={1.5} aria-label={undefined} aria-busy={false}>
        {stats().map((item) => (
          <Grid key={item.label} size={{ xs: 6, md: 3 }}>
            <Card sx={{ borderRadius: 2 }}>
              <Box sx={{ px: 2, py: 1.5, display: "flex", flexDirection: "column", gap: 0.375 }}>
                <Typography variant="caption" color="text.secondary">
                  {t(item.label)}
                </Typography>
                <Typography component="div" sx={{ fontSize: 20, lineHeight: 1.25, fontWeight: 700, letterSpacing: "-0.02em" }}>
                  {item.value}
                </Typography>
                {item.hint ? (
                  <Typography
                    variant="caption"
                    color="text.secondary"
                    sx={{ fontSize: 11.5, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
                  >
                    {t(item.hint)}
                  </Typography>
                ) : null}
              </Box>
            </Card>
          </Grid>
        ))}
      </Grid>

      <Card>
        <Box
          sx={{
            display: "flex",
            flexDirection: "column",
            gap: "0.5rem",
            paddingInline: "1rem",
            paddingTop: "0.875rem",
            paddingBottom: "0.25rem",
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
            {t("访问密钥列表")}
          </Typography>
        </Box>
        <CardContent>
          {props.items.length > 0 ? (
            <TableContainer>
              <Table size="small" sx={{ "& .MuiTableCell-root": { py: 1.35, px: 2 } }}>
                <TableHead>
                  <TableRow>
                    <TableCell>{t("密钥")}</TableCell>
                    <TableCell>{t("状态")}</TableCell>
                    <TableCell align="right" sx={{ whiteSpace: "nowrap" }}>{t("累计用量")}</TableCell>
                    <TableCell align="right" sx={{ whiteSpace: "nowrap" }}>{t("累计费用")}</TableCell>
                    <TableCell>{t("允许使用的上游")}</TableCell>
                    <TableCell>{t("日志")}</TableCell>
                    <TableCell>{t("到期")}</TableCell>
                    <TableCell sx={{ textAlign: "right" }}>
                      {t("操作")}
                    </TableCell>
                  </TableRow>
                </TableHead>
                <TableBody>
                  {props.items.map((item) => {
                    const status = keyStatus(item);
                    const usage = item.apiKey.lifetime_usage;
                    const limit = item.apiKey.usage_limit;
                    return (
                      <TableRow
                        key={item.apiKey.id}
                        hover
                        sx={{ cursor: "pointer" }}
                        onClick={() => openDetails(item)}
                      >
                        <TableCell>
                          <Box
                            sx={{
                              display: "flex",
                              alignItems: "baseline",
                              gap: "0.5rem",
                            }}
                          >
                            <Box
                              sx={{
                                fontSize: "0.8125rem",
                                lineHeight: "calc(1.25 / 0.875)",
                                fontWeight: "500",
                                color: "var(--mui-palette-text-primary)",
                              }}
                              component="strong"
                            >
                              {item.apiKey.name}
                            </Box>
                            <Box
                              sx={{
                                fontSize: "0.75rem",
                                lineHeight: "calc(1 / 0.75)",
                                color: "var(--mui-palette-text-secondary)",
                              }}
                              component="span"
                            >
                              #{item.apiKey.id}
                            </Box>
                          </Box>
                        </TableCell>
                        <TableCell>
                          <Chip
                            sx={{ height: 20, fontSize: 11, fontWeight: 500 }}
                            color={
                              (
                                {
                                  normal: "success",
                                  warning: "warning",
                                  error: "error",
                                  disabled: "error",
                                  draft: "default",
                                  archived: "default",
                                } as const
                              )[status.tone]
                            }
                            label={t(status.label)}
                          />
                        </TableCell>
                        <TableCell
                          align="right"
                          title={
                            usage && (usage.observed_requests > 0 || usage.total_tokens > 0)
                              ? formatMillions(usage.total_tokens)
                              : undefined
                          }
                          sx={{ whiteSpace: "nowrap", fontVariantNumeric: "tabular-nums" }}
                        >
                          {observedTokens(usage)}
                          {limit?.kind === "tokens" && (
                            <Typography component="div" variant="caption" color="text.secondary">
                              {t("上限 {{value}}", { value: formatCompactInteger(limit.value) })}
                            </Typography>
                          )}
                        </TableCell>
                        <TableCell
                          align="right"
                          title={usage?.cost_usd != null ? `$${usage.cost_usd}` : undefined}
                          sx={{ whiteSpace: "nowrap", fontVariantNumeric: "tabular-nums" }}
                        >
                          {formatApiKeyCost(usage?.cost_usd)}
                          {limit?.kind === "cost_usd" && (
                            <Typography component="div" variant="caption" color="text.secondary">
                              {t("上限 {{value}}", { value: formatApiKeyCost(limit.value) })}
                            </Typography>
                          )}
                          {formatPolicyTags(
                            item.apiKey.policy_limits,
                            item.apiKey.window_usage,
                            t,
                          ).length > 0 && (
                            <Typography component="div" variant="caption" color="text.secondary">
                              {formatPolicyTags(
                                item.apiKey.policy_limits,
                                item.apiKey.window_usage,
                                t,
                              ).join(" · ")}
                            </Typography>
                          )}
                        </TableCell>
                        <TableCell
                          sx={{
                            fontSize: "0.75rem",
                            lineHeight: "calc(1 / 0.75)",
                            color: "var(--mui-palette-text-secondary)",
                          }}
                        >
                          {props.providers
                            .filter((p) =>
                              item.apiKey.allowed_provider_ids?.includes(
                                p.provider.id,
                              ),
                            )
                            .map((p) => p.provider.name)
                            .join(", ") || "—"}
                        </TableCell>
                        <TableCell sx={{ fontSize: 12, color: item.apiKey.log_enabled ? "text.primary" : "text.secondary" }}>
                          {t(item.apiKey.log_enabled ? "开启" : "关闭")}
                        </TableCell>
                        <TableCell>
                          {item.apiKey.expires_at_ms
                            ? formatDateTime(item.apiKey.expires_at_ms)
                            : t("不过期")}
                        </TableCell>
                        <TableCell sx={{ textAlign: "right" }}>
                          <Box
                            sx={{
                              display: "flex",
                              justifyContent: "flex-end",
                              gap: "0.5rem",
                            }}
                          >
                            <Button
                              type="button"
                              size="small"
                              variant="text"
                              onClick={(event) => {
                                event.stopPropagation();
                                openDetails(item);
                              }}
                            >
                              {t("查看")}
                            </Button>
                            <Button
                              type="button"
                              size="small"
                              variant="text"
                              aria-label={
                                item.apiKey.enabled
                                  ? t("停用密钥")
                                  : t("启用密钥")
                              }
                              disabled={busy === `toggle-${item.apiKey.id}`}
                              onClick={(event) => {
                                event.stopPropagation();
                                void toggleEnabled(item, !item.apiKey.enabled);
                              }}
                            >
                              <Power sx={{ fontSize: 16 }} color={item.apiKey.enabled ? "inherit" : "error"} />
                            </Button>
                          </Box>
                        </TableCell>
                      </TableRow>
                    );
                  })}
                </TableBody>
              </Table>
            </TableContainer>
          ) : (
            <Box sx={{ py: 6, px: 2, textAlign: "center" }}>
              <Typography variant="subtitle1">{t("还没有密钥")}</Typography>
              <Typography color="text.secondary" sx={{ mt: 1 }}>
                {t("先创建第一条访问密钥，再提供给接入方使用。")}
              </Typography>
              <Box sx={{ mt: 2 }}>
                {
                  <Button type="button" onClick={openCreateDrawer}>
                    {t("创建访问密钥")}
                  </Button>
                }
              </Box>
            </Box>
          )}
        </CardContent>
      </Card>

      <Drawer
        anchor="right"
        open={createOpen}
        onClose={closeCreateDrawer}
        slotProps={{
          paper: {
            role: "dialog",
            "aria-modal": true,
            "aria-label": t("创建访问密钥"),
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
              {t("创建访问密钥")}
            </Typography>
            <Typography color="text.secondary" sx={{ mt: 1 }}>
              {t("填写必要信息后立即生成。")}
            </Typography>
          </Box>
          <IconButton aria-label={t("关闭")} onClick={closeCreateDrawer}>
            <CloseOutlined />
          </IconButton>
        </Box>
        <Box
          sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
        >
          <Box
            sx={{ display: "flex", flexDirection: "column", gap: "0.75rem" }}
            onSubmit={(event) => void submitCreate(event)}
            component="form"
          >
            {formError ? <Alert severity="error">{formError}</Alert> : null}
            <Box sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
              <FormControl>
                <TextField
                  name="name"
                  placeholder={t("team-default")}
                  label={t("名称")}
                />
              </FormControl>
              <FormControl>
                <TextField
                  label={t("到期时间")}
                  name="expires_at"
                  type="datetime-local"
                  slotProps={{ inputLabel: { shrink: true } }}
                />
                <FormHelperText>{t("留空表示不过期。")}</FormHelperText>
              </FormControl>
              <ApiKeyLimitFields />
              <ApiKeyPolicyFields />
              <Box>
                <FormControl fullWidth>
                  <InputLabel id={`${formId}-create-providers`}>
                    {t("允许使用的上游")}
                  </InputLabel>
                  <Select
                    labelId={`${formId}-create-providers`}
                    label={t("允许使用的上游")}
                    multiple
                    value={createGroupIds}
                    onChange={(event) => {
                      const value = event.target.value;
                      setCreateGroupIds(
                        (typeof value === "string" ? value.split(",") : value)
                          .map(Number)
                          .filter(Number.isFinite),
                      );
                    }}
                    renderValue={(selectedIds) =>
                      props.providers
                        .map((item) => item.provider)
                        .filter((group) => selectedIds.includes(group.id))
                        .map((group) => group.name)
                        .join(", ")
                    }
                  >
                    {props.providers
                      .map((item) => item.provider)
                      .map((group) => (
                        <MenuItem key={group.id} value={group.id}>
                          <Checkbox
                            checked={createGroupIds.includes(group.id)}
                          />
                          <ListItemText primary={group.name} />
                        </MenuItem>
                      ))}
                  </Select>
                  <FormHelperText>
                    {t(
                      "仅允许所选上游；空列表表示无权限，新上游不会自动加入。",
                    )}
                  </FormHelperText>
                </FormControl>
              </Box>
            </Box>
            <Box
              sx={{
                display: "grid",
                gap: "0.75rem",
                "@media (width >= 48rem)": {
                  gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                },
              }}
            >
              <Box
                sx={{
                  display: "flex",
                  minHeight: "2.25rem",
                  alignItems: "center",
                  gap: "0.625rem",
                  borderStyle: "solid",
                  borderWidth: "1px",
                  borderColor:
                    "color-mix(in oklab, var(--mui-palette-divider) 60%, transparent)",
                  backgroundColor:
                    "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                  paddingInline: "0.75rem",
                  paddingBlock: "0.5rem",
                  fontSize: "0.875rem",
                  color: "var(--mui-palette-text-secondary)",
                  borderRadius: "8px",
                }}
                component="label"
              >
                <Checkbox name="enabled" defaultChecked />
                <Box component="span">{t("创建后立即启用")}</Box>
              </Box>
              <Box
                sx={{
                  display: "flex",
                  minHeight: "2.25rem",
                  alignItems: "center",
                  gap: "0.625rem",
                  borderStyle: "solid",
                  borderWidth: "1px",
                  borderColor:
                    "color-mix(in oklab, var(--mui-palette-divider) 60%, transparent)",
                  backgroundColor:
                    "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                  paddingInline: "0.75rem",
                  paddingBlock: "0.5rem",
                  fontSize: "0.875rem",
                  color: "var(--mui-palette-text-secondary)",
                  borderRadius: "8px",
                }}
                component="label"
              >
                <Checkbox name="log_enabled" defaultChecked />
                <Box component="span">{t("记录请求元数据")}</Box>
              </Box>
            </Box>
            <Button
              loading={Boolean(busy === "create")}
              type="submit"
              disabled={busy === "create" || created !== null}
            >
              {t(busy === "create" ? "创建中…" : "创建访问密钥")}
            </Button>
            {created
              ? ((createdKey) => (
                  <Card
                    sx={{
                      borderColor:
                        "color-mix(in srgb, var(--mui-palette-success-main) 35%, var(--mui-palette-divider))",
                      backgroundColor:
                        "color-mix(in srgb, var(--mui-palette-success-main) 8%, var(--mui-palette-background-paper))",
                    }}
                  >
                    <CardContent
                      sx={{
                        display: "flex",
                        flexDirection: "column",
                        gap: "0.5rem",
                        padding: "1rem",
                      }}
                    >
                      <Box
                        sx={{
                          fontSize: "0.875rem",
                          lineHeight: "calc(1.25 / 0.875)",
                          fontWeight: "500",
                          color: "var(--mui-palette-text-primary)",
                        }}
                      >
                        {t("明文密钥只展示一次")}
                      </Box>
                      <Box
                        sx={{
                          wordBreak: "break-all",
                          fontSize: "0.875rem",
                          lineHeight: "calc(1.25 / 0.875)",
                          color: "var(--mui-palette-text-primary)",
                        }}
                        component="code"
                      >
                        {createdKey.api_key}
                      </Box>
                      <Box>
                        <Button
                          type="button"
                          size="small"
                          variant="outlined"
                          onClick={() =>
                            void navigator.clipboard
                              .writeText(createdKey.api_key)
                              .then(() => props.onMessage(t("新密钥已复制。")))
                          }
                        >
                          <Copy />
                          {t("复制")}
                        </Button>
                      </Box>
                    </CardContent>
                  </Card>
                ))(created)
              : null}
            {created ? (
              <ClientQuickConnectPanel
                gatewayBase={props.settings.apiBase}
                apiKey={created.api_key}
                onMessage={props.onMessage}
              />
            ) : null}
          </Box>
        </Box>
      </Drawer>

      <Drawer
        anchor="right"
        open={quickConnectOpen}
        onClose={() => setQuickConnectOpen(false)}
        slotProps={{
          paper: {
            role: "dialog",
            "aria-modal": true,
            "aria-label": t("免改配置一键接入"),
            sx: { width: { xs: "100%", sm: 620 }, maxWidth: "100%" },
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
            <Typography component="h2" variant="h2">
              {t("免改配置一键接入")}
            </Typography>
            <Typography color="text.secondary" sx={{ mt: 0.75 }}>
              {t(
                "无需修改客户端本地配置文件，复制命令即可启动，或安装 Faro CLI 统一登录使用。",
              )}
            </Typography>
          </Box>
          <IconButton
            aria-label={t("关闭")}
            onClick={() => setQuickConnectOpen(false)}
          >
            <CloseOutlined />
          </IconButton>
        </Box>
        <Box
          sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
        >
          <ClientQuickConnectPanel
            gatewayBase={props.settings.apiBase}
            onMessage={props.onMessage}
          />
        </Box>
      </Drawer>

      <Drawer
        anchor="right"
        open={!!selected}
        onClose={() => setSelectedId(null)}
        slotProps={{
          paper: {
            role: "dialog",
            "aria-modal": true,
            "aria-label": t(selected?.apiKey.name ?? "密钥详情"),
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
              {t(selected?.apiKey.name ?? "密钥详情")}
            </Typography>
            <Typography color="text.secondary" sx={{ mt: 1 }}>
              {selected?.apiKey.created_at_ms != null
                ? t("创建于 {{time}}", { time: formatDateTime(selected.apiKey.created_at_ms) })
                : selected ? `#${selected.apiKey.id}` : undefined}
            </Typography>
          </Box>
          <IconButton
            aria-label={t("关闭")}
            onClick={() => setSelectedId(null)}
          >
            <CloseOutlined />
          </IconButton>
        </Box>
        <Box
          sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
        >
          {selected
            ? ((item) => {
                const data = item;
                const status = keyStatus(data);
                const usage = data.apiKey.lifetime_usage;
                return (
                  <Box
                    sx={{
                      display: "flex",
                      flexDirection: "column",
                      gap: "1rem",
                    }}
                  >
                    <Stack direction={{ xs: "column", sm: "row" }} spacing={{ xs: 1, sm: 3 }}>
                      <Box>
                        <Typography variant="caption" color="text.secondary">{t("累计用量")}</Typography>
                        <Typography
                          variant="subtitle1"
                          title={
                            usage && (usage.observed_requests > 0 || usage.total_tokens > 0)
                              ? formatMillions(usage.total_tokens)
                              : undefined
                          }
                          sx={{ fontVariantNumeric: "tabular-nums" }}
                        >
                          {observedTokens(usage)}
                        </Typography>
                      </Box>
                      <Box>
                        <Typography variant="caption" color="text.secondary">{t("累计费用")}</Typography>
                        <Typography
                          variant="subtitle1"
                          title={usage?.cost_usd != null ? `$${usage.cost_usd}` : undefined}
                          sx={{ fontVariantNumeric: "tabular-nums" }}
                        >
                          {formatApiKeyCost(usage?.cost_usd)}
                        </Typography>
                        {usage && usage.total_tokens > 0 && (
                          <Typography variant="caption" color="text.secondary">
                            {t("已计价用量 {{value}}", { value: formatCompactInteger(usage.priced_tokens) })}
                          </Typography>
                        )}
                      </Box>
                    </Stack>
                    {data.apiKey.window_usage || data.apiKey.policy_limits ? (
                      <Stack
                        direction="row"
                        useFlexGap
                        spacing={1}
                        sx={{ flexWrap: "wrap" }}
                      >
                        <Chip
                          size="small"
                          variant="outlined"
                          label={`5h ${formatApiKeyCost(data.apiKey.window_usage?.spend_5h_usd ?? "0")}${
                            data.apiKey.policy_limits?.cost_5h_usd
                              ? ` / ${formatApiKeyCost(data.apiKey.policy_limits.cost_5h_usd)}`
                              : ""
                          }`}
                        />
                        <Chip
                          size="small"
                          variant="outlined"
                          label={`${t("今日")} ${formatApiKeyCost(data.apiKey.window_usage?.spend_daily_usd ?? "0")}${
                            data.apiKey.policy_limits?.cost_daily_usd
                              ? ` / ${formatApiKeyCost(data.apiKey.policy_limits.cost_daily_usd)}`
                              : ""
                          }`}
                        />
                        <Chip
                          size="small"
                          variant="outlined"
                          label={`${t("本周")} ${formatApiKeyCost(data.apiKey.window_usage?.spend_weekly_usd ?? "0")}${
                            data.apiKey.policy_limits?.cost_weekly_usd
                              ? ` / ${formatApiKeyCost(data.apiKey.policy_limits.cost_weekly_usd)}`
                              : ""
                          }`}
                        />
                        <Chip
                          size="small"
                          variant="outlined"
                          label={`${t("本月")} ${formatApiKeyCost(data.apiKey.window_usage?.spend_monthly_usd ?? "0")}${
                            data.apiKey.policy_limits?.cost_monthly_usd
                              ? ` / ${formatApiKeyCost(data.apiKey.policy_limits.cost_monthly_usd)}`
                              : ""
                          }`}
                        />
                        {data.apiKey.policy_limits?.rpm_limit ? (
                          <Chip
                            size="small"
                            variant="outlined"
                            label={`RPM ${data.apiKey.policy_limits.rpm_limit}`}
                          />
                        ) : null}
                        {data.apiKey.policy_limits?.max_concurrency ? (
                          <Chip
                            size="small"
                            variant="outlined"
                            label={`${t("并发")} ${data.apiKey.policy_limits.max_concurrency}`}
                          />
                        ) : null}
                      </Stack>
                    ) : null}
                    <Box
                      sx={{
                        display: "grid",
                        gap: "0.625rem",
                        "@media (width >= 48rem)": {
                          gridTemplateColumns: "repeat(3, minmax(0, 1fr))",
                        },
                      }}
                    >
                      <Box
                        sx={{
                          borderStyle: "solid",
                          borderWidth: "1px",
                          borderColor:
                            "color-mix(in oklab, var(--mui-palette-divider) 70%, transparent)",
                          backgroundColor:
                            "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                          padding: "0.75rem",
                          borderRadius: "8px",
                        }}
                      >
                        <Box
                          sx={{
                            fontSize: "0.75rem",
                            fontWeight: "600",
                            textTransform: "uppercase",
                            letterSpacing: "0.08em",
                            color: "var(--mui-palette-text-secondary)",
                          }}
                        >
                          {t("状态")}
                        </Box>
                        <Box sx={{ marginTop: "0.375rem" }}>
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
                              )[status.tone]
                            }
                            label={t(status.label)}
                          />
                        </Box>
                      </Box>
                      <Box
                        sx={{
                          borderStyle: "solid",
                          borderWidth: "1px",
                          borderColor:
                            "color-mix(in oklab, var(--mui-palette-divider) 70%, transparent)",
                          backgroundColor:
                            "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                          padding: "0.75rem",
                          borderRadius: "8px",
                        }}
                      >
                        <Box
                          sx={{
                            fontSize: "0.75rem",
                            fontWeight: "600",
                            textTransform: "uppercase",
                            letterSpacing: "0.08em",
                            color: "var(--mui-palette-text-secondary)",
                          }}
                        >
                          {t("请求元数据")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            fontSize: "0.875rem",
                            lineHeight: "calc(1.25 / 0.875)",
                            fontWeight: "600",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(data.apiKey.log_enabled ? "开启" : "关闭")}
                        </Box>
                      </Box>
                      <Box
                        sx={{
                          borderStyle: "solid",
                          borderWidth: "1px",
                          borderColor:
                            "color-mix(in oklab, var(--mui-palette-divider) 70%, transparent)",
                          backgroundColor:
                            "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                          padding: "0.75rem",
                          borderRadius: "8px",
                        }}
                      >
                        <Box
                          sx={{
                            fontSize: "0.75rem",
                            fontWeight: "600",
                            textTransform: "uppercase",
                            letterSpacing: "0.08em",
                            color: "var(--mui-palette-text-secondary)",
                          }}
                        >
                          {t("到期")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            fontSize: "0.875rem",
                            lineHeight: "calc(1.25 / 0.875)",
                            fontWeight: "600",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {data.apiKey.expires_at_ms
                            ? formatDateTime(data.apiKey.expires_at_ms)
                            : t("不过期")}
                        </Box>
                      </Box>
                    </Box>

                    <Box
                      sx={{
                        display: "flex",
                        flexDirection: "column",
                        gap: "0.75rem",
                      }}
                      onSubmit={(event) => void submitUpdate(event)}
                      component="form"
                    >
                      {formError ? (
                        <Alert severity="error">{formError}</Alert>
                      ) : null}
                      <Box
                        sx={{
                          display: "flex",
                          flexDirection: "column",
                          gap: "1rem",
                        }}
                      >
                        <FormControl>
                          <TextField
                            label={t("名称")}
                            name="name"
                            defaultValue={data.apiKey.name}
                          />
                        </FormControl>
                        <FormControl>
                          <TextField
                            label={t("到期时间")}
                            name="expires_at"
                            type="datetime-local"
                            slotProps={{ inputLabel: { shrink: true } }}
                            defaultValue={formatDateTimeLocalInput(
                              data.apiKey.expires_at_ms,
                            )}
                          />
                        </FormControl>
                        <ApiKeyLimitFields key={data.apiKey.id} limit={data.apiKey.usage_limit} />
                        <ApiKeyPolicyFields
                          key={`policy-${data.apiKey.id}-${JSON.stringify(data.apiKey.policy_limits ?? null)}`}
                          limits={data.apiKey.policy_limits}
                        />
                        <Box>
                          <FormControl fullWidth>
                            <InputLabel id={`${formId}-edit-providers`}>
                              {t("允许使用的上游")}
                            </InputLabel>
                            <Select
                              labelId={`${formId}-edit-providers`}
                              label={t("允许使用的上游")}
                              multiple
                              value={editGroupIds}
                              onChange={(event) => {
                                const value = event.target.value;
                                setEditGroupIds(
                                  (typeof value === "string"
                                    ? value.split(",")
                                    : value
                                  )
                                    .map(Number)
                                    .filter(Number.isFinite),
                                );
                              }}
                              renderValue={(selectedIds) =>
                                props.providers
                                  .map((item) => item.provider)
                                  .filter((group) =>
                                    selectedIds.includes(group.id),
                                  )
                                  .map((group) => group.name)
                                  .join(", ")
                              }
                            >
                              {props.providers
                                .map((item) => item.provider)
                                .map((group) => (
                                  <MenuItem key={group.id} value={group.id}>
                                    <Checkbox
                                      checked={editGroupIds.includes(group.id)}
                                    />
                                    <ListItemText primary={group.name} />
                                  </MenuItem>
                                ))}
                            </Select>
                          </FormControl>
                        </Box>
                      </Box>

                      <Box
                        sx={{
                          display: "grid",
                          gap: "0.75rem",
                          "@media (width >= 48rem)": {
                            gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                          },
                        }}
                      >
                        <Box
                          sx={{
                            display: "flex",
                            minHeight: "2.25rem",
                            alignItems: "center",
                            gap: "0.625rem",
                            borderStyle: "solid",
                            borderWidth: "1px",
                            borderColor:
                              "color-mix(in oklab, var(--mui-palette-divider) 60%, transparent)",
                            backgroundColor:
                              "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                            paddingInline: "0.75rem",
                            paddingBlock: "0.5rem",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-secondary)",
                            borderRadius: "8px",
                          }}
                          component="label"
                        >
                          <Checkbox
                            name="enabled"
                            defaultChecked={data.apiKey.enabled}
                          />
                          <Box component="span">{t("启用密钥")}</Box>
                        </Box>
                        <Box
                          sx={{
                            display: "flex",
                            minHeight: "2.25rem",
                            alignItems: "center",
                            gap: "0.625rem",
                            borderStyle: "solid",
                            borderWidth: "1px",
                            borderColor:
                              "color-mix(in oklab, var(--mui-palette-divider) 60%, transparent)",
                            backgroundColor:
                              "color-mix(in oklab, var(--mui-palette-action-hover) 20%, transparent)",
                            paddingInline: "0.75rem",
                            paddingBlock: "0.5rem",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-secondary)",
                            borderRadius: "8px",
                          }}
                          component="label"
                        >
                          <Checkbox
                            name="log_enabled"
                            defaultChecked={data.apiKey.log_enabled}
                          />
                          <Box component="span">{t("记录请求元数据")}</Box>
                        </Box>
                      </Box>

                      <Box
                        sx={{
                          display: "flex",
                          flexWrap: "wrap",
                          gap: "0.5rem",
                        }}
                      >
                        <Button
                          loading={Boolean(busy === `update-${data.apiKey.id}`)}
                          type="submit"
                          disabled={busy === `update-${data.apiKey.id}`}
                        >
                          {t(
                            busy === `update-${data.apiKey.id}`
                              ? "保存中…"
                              : "保存更改",
                          )}
                        </Button>
                        <Button
                          type="button"
                          variant="outlined"
                          disabled={busy === `toggle-${data.apiKey.id}`}
                          onClick={() =>
                            void toggleEnabled(data, !data.apiKey.enabled)
                          }
                        >
                          <Power />
                          {t(data.apiKey.enabled ? "停用" : "启用")}
                        </Button>
                        <Button
                          type="button"
                          variant="outlined"
                          disabled={busy === `delete-${data.apiKey.id}`}
                          onClick={() => {
                            setFormError(null);
                            setRemoveItem(data);
                          }}
                        >
                          <Trash2 />
                          {t("删除")}
                        </Button>
                      </Box>
                    </Box>
                  </Box>
                );
              })(selected)
            : null}
        </Box>
      </Drawer>
      <Dialog
        open={removeItem !== null}
        onClose={busy !== null ? undefined : () => setRemoveItem(null)}
        aria-label={t("删除访问密钥")}
      >
        <DialogTitle>{t("删除访问密钥")}</DialogTitle>
        <DialogContent>
          {formError ? <Alert severity="error">{formError}</Alert> : null}
          <DialogContentText>
            {removeItem
              ? t("删除密钥“{{name}}”？该操作不可撤销。", {
                  name: removeItem.apiKey.name,
                })
              : ""}
          </DialogContentText>
        </DialogContent>
        <DialogActions>
          <Button
            autoFocus
            variant="outlined"
            disabled={busy !== null}
            onClick={() => setRemoveItem(null)}
          >
            {t("取消")}
          </Button>
          <Button
            color="error"
            loading={busy !== null}
            onClick={() => {
              if (removeItem) void handleDelete(removeItem);
            }}
          >
            {t("确认删除")}
          </Button>
        </DialogActions>
      </Dialog>
    </Box>
  );
}
