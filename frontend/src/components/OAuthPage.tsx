import AddOutlined from "@mui/icons-material/AddOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import DeleteOutlined from "@mui/icons-material/DeleteOutlined";
import InfoOutlined from "@mui/icons-material/InfoOutlined";
import LoginOutlined from "@mui/icons-material/LoginOutlined";
import PowerSettingsNewOutlined from "@mui/icons-material/PowerSettingsNewOutlined";
import RefreshOutlined from "@mui/icons-material/RefreshOutlined";
import TuneOutlined from "@mui/icons-material/TuneOutlined";
import Alert from "@mui/material/Alert";
import AlertTitle from "@mui/material/AlertTitle";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Chip from "@mui/material/Chip";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogContentText from "@mui/material/DialogContentText";
import DialogTitle from "@mui/material/DialogTitle";
import Drawer from "@mui/material/Drawer";
import IconButton from "@mui/material/IconButton";
import LinearProgress from "@mui/material/LinearProgress";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Select from "@mui/material/Select";
import Stack from "@mui/material/Stack";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TableRow from "@mui/material/TableRow";
import Tooltip from "@mui/material/Tooltip";
import Typography from "@mui/material/Typography";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useSearchParams } from "react-router";

import { usePageHeaderSlot } from "@/App";
import {
  CodexOAuthLoginDialog,
  CreditsMeta,
  QuotaWindowRow,
  codexStrategyDescription,
  formatPlan,
  formatQuantity,
  isProTierCodexPlan,
  resolveCodexQuotaWindows,
} from "@/components/CodexOAuthPanel";
import { UpstreamKeyModels } from "@/components/UpstreamKeyModels";
import {
  createProvider,
  deleteProvider,
  deleteProviderKey,
  loadUpstreamConfig,
  refreshCodexOAuthQuota,
  updateProvider,
  updateProviderKey,
} from "@/lib/api";
import {
  formatCompactInteger,
  formatDateTime,
  quotaTextColor,
} from "@/lib/format";
import { useI18n } from "@/lib/i18n";
import { routingAvailabilityLabel } from "@/lib/routingAvailability";
import type {
  CodexQuotaWindow,
  ConnectionSettings,
  CreateProviderInput,
  KeySelectionStrategy,
  ProviderWorkspace,
  UpstreamKeyMeta,
} from "@/lib/types";

const CODEX_PROVIDER_TYPE = "openai_codex_oauth";
const CODEX_DEFAULT_BASE_URL = "https://chatgpt.com/backend-api/codex";
const DEFAULT_CODEX_PROVIDER: Omit<CreateProviderInput, "priority" | "weight"> =
  {
    name: "OpenAI Codex OAuth",
    provider_type: CODEX_PROVIDER_TYPE,
    enabled: true,
    supports_include_usage: true,
    websocket_enabled: true,
    beta_features: ["responses-http-to-ws"],
    request_overrides: { headers: [], body: [] },
    key_selection_strategy: "round_robin",
    max_attempts: 2,
    max_concurrency: null,
    circuit_breaker_enabled: true,
    circuit_breaker_failure_threshold: 3,
    circuit_breaker_open_ms: 30_000,
    circuit_breaker_half_open_success_threshold: 2,
  };

interface OAuthPageProps {
  settings: ConnectionSettings;
  items: ProviderWorkspace[];
  loading: boolean;
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
}

interface PendingLogin {
  providerId: number;
  replaceKeyId: number | null;
  attemptId: number;
}

export function OAuthPage(props: OAuthPageProps) {
  const { t } = useI18n();
  const headerSlot = usePageHeaderSlot();
  const [searchParams, setSearchParams] = useSearchParams();
  const [creatingProvider, setCreatingProvider] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [detailsState, setDetailsState] = useState<{
    providerId: number;
    workspace: ProviderWorkspace;
  } | null>(null);
  const [detailsLoading, setDetailsLoading] = useState(false);
  const [detailsError, setDetailsError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [pendingLogin, setPendingLogin] = useState<PendingLogin | null>(null);
  const [inspectedKeyId, setInspectedKeyId] = useState<number | null>(null);
  const [modelAccount, setModelAccount] = useState<UpstreamKeyMeta | null>(
    null,
  );
  const [pendingDelete, setPendingDelete] = useState<UpstreamKeyMeta | null>(
    null,
  );
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const deleteCancelRef = useRef<HTMLButtonElement>(null);
  const loginSequenceRef = useRef(0);
  const loadSeqRef = useRef(0);

  const codexProviders = useMemo(
    () =>
      props.items.filter(
        (item) => item.provider.provider_type === CODEX_PROVIDER_TYPE,
      ),
    [props.items],
  );
  const requestedProviderId = Number(searchParams.get("provider"));
  const selected =
    codexProviders.find((item) => item.provider.id === requestedProviderId) ??
    codexProviders[0] ??
    null;
  const selectedProviderId = selected?.provider.id ?? null;

  useEffect(() => {
    if (
      !selected ||
      searchParams.get("provider") === String(selected.provider.id)
    )
      return;
    const next = new URLSearchParams(searchParams);
    next.set("provider", String(selected.provider.id));
    setSearchParams(next, { replace: true });
  }, [searchParams, selected, setSearchParams]);

  const reloadWorkspace = useCallback(
    async (providerId: number) => {
      const seq = ++loadSeqRef.current;
      setDetailsLoading(true);
      setDetailsError(null);
      try {
        const loaded = await loadUpstreamConfig(props.settings, providerId);
        if (seq === loadSeqRef.current) {
          setDetailsState({ providerId, workspace: loaded });
        }
      } catch (cause) {
        if (seq === loadSeqRef.current) {
          setDetailsError(
            cause instanceof Error ? cause.message : String(cause),
          );
        }
      } finally {
        if (seq === loadSeqRef.current) {
          setDetailsLoading(false);
        }
      }
    },
    [props.settings],
  );

  useEffect(() => {
    if (selectedProviderId === null) {
      setDetailsState(null);
      setDetailsError(null);
      setDetailsLoading(false);
      return;
    }
    void reloadWorkspace(selectedProviderId);
  }, [reloadWorkspace, selectedProviderId]);

  const selectProvider = (providerId: number) => {
    setInspectedKeyId(null);
    const next = new URLSearchParams(searchParams);
    next.set("provider", String(providerId));
    setSearchParams(next);
  };

  const openLogin = (providerId: number, replaceKeyId: number | null) => {
    loginSequenceRef.current += 1;
    setPendingLogin({
      providerId,
      replaceKeyId,
      attemptId: loginSequenceRef.current,
    });
  };

  const refreshBoth = async (providerId: number, message?: string) => {
    await Promise.all([
      reloadWorkspace(providerId),
      props.onRefresh(message),
    ]);
  };

  const createAndLogin = async () => {
    setCreatingProvider(true);
    setCreateError(null);
    let providerId: number | null = null;
    try {
      const provider = await createProvider(props.settings, {
        ...DEFAULT_CODEX_PROVIDER,
        endpoints: [
          {
            name: "Codex",
            base_url: CODEX_DEFAULT_BASE_URL,
            enabled: true,
            priority: 100,
            weight: 1,
          },
        ],
      });
      providerId = provider.id;
      await props.onRefresh(t("Codex OAuth 上游已创建。"));
      selectProvider(provider.id);
      openLogin(provider.id, null);
    } catch (cause) {
      const message =
        cause instanceof Error
          ? cause.message
          : t("创建 Codex OAuth 上游失败。");
      if (providerId !== null) {
        try {
          await deleteProvider(props.settings, providerId);
        } catch (rollbackCause) {
          const rollbackMessage =
            rollbackCause instanceof Error
              ? rollbackCause.message
              : t("自动回滚失败。");
          const combined = t("{{message}} 自动回滚失败：{{rollback}}", {
            message,
            rollback: rollbackMessage,
          });
          setCreateError(combined);
          props.onMessage(combined);
          return;
        }
      }
      setCreateError(message);
      props.onMessage(message);
    } finally {
      setCreatingProvider(false);
    }
  };

  const workspace =
    selected && detailsState?.providerId === selected.provider.id
      ? detailsState.workspace
      : null;
  const accounts = workspace?.keys ?? [];
  const inspectedKey =
    accounts.find((item) => item.id === inspectedKeyId) ?? null;

  const poolSummary = useMemo(() => {
    const routable = accounts.filter(
      (key) => key.routing_availability?.available,
    ).length;
    const cycleValues: number[] = [];
    for (const key of accounts) {
      if (!key.enabled) continue;
      const resolved = resolveCodexQuotaWindows(
        key.codex_oauth?.quota,
        key.codex_oauth?.plan_type,
        t,
      );
      if (resolved.cycleWindow) {
        cycleValues.push(resolved.cycleWindow.window.remaining_percent);
      }
    }
    const avgCycle =
      cycleValues.length > 0
        ? Math.round(
            cycleValues.reduce((acc, v) => acc + v, 0) / cycleValues.length,
          )
        : null;
    return { total: accounts.length, routable, avgCycle };
  }, [accounts, t]);

  const refreshQuota = async (key: UpstreamKeyMeta) => {
    if (!selected) return;
    setBusy(`quota-${key.id}`);
    try {
      await refreshCodexOAuthQuota(props.settings, key.id);
      await refreshBoth(
        selected.provider.id,
        t("账号 {{name}} 的余量已刷新。", {
          name: key.codex_oauth?.email_masked ?? key.name,
        }),
      );
    } catch (cause) {
      props.onMessage(
        cause instanceof Error ? cause.message : t("刷新余量失败。"),
      );
    } finally {
      setBusy(null);
    }
  };

  const refreshAllQuotas = async () => {
    if (!selected || accounts.length === 0) return;
    setBusy("quota-all");
    try {
      const results = await Promise.allSettled(
        accounts.map((key) => refreshCodexOAuthQuota(props.settings, key.id)),
      );
      const okCount = results.filter((r) => r.status === "fulfilled").length;
      const failedCount = results.length - okCount;
      const summaryMsg =
        failedCount === 0
          ? t("已刷新全部 {{count}} 个账号的余量。", {
              count: results.length,
            })
          : t("已刷新 {{ok}} / {{total}} 个账号余量，{{failed}} 个失败。", {
              ok: okCount,
              total: results.length,
              failed: failedCount,
            });
      await refreshBoth(selected.provider.id, summaryMsg);
    } finally {
      setBusy(null);
    }
  };

  const toggleAccount = async (key: UpstreamKeyMeta) => {
    if (!selected) return;
    setBusy(`toggle-${key.id}`);
    try {
      await updateProviderKey(props.settings, key.id, {
        name: key.name,
        enabled: !key.enabled,
        priority: key.priority,
        weight: key.weight,
      });
      await refreshBoth(
        selected.provider.id,
        t("账号 {{name}} 已{{state}}。", {
          name: key.codex_oauth?.email_masked ?? key.name,
          state: t(key.enabled ? "禁用" : "启用"),
        }),
      );
    } catch (cause) {
      props.onMessage(
        cause instanceof Error ? cause.message : t("更新账号状态失败。"),
      );
    } finally {
      setBusy(null);
    }
  };

  const confirmDeleteAccount = async () => {
    if (!selected || !pendingDelete) return;
    const target = pendingDelete;
    setBusy(`delete-${target.id}`);
    setDeleteError(null);
    try {
      await deleteProviderKey(props.settings, target.id);
      setPendingDelete(null);
      if (inspectedKeyId === target.id) setInspectedKeyId(null);
      await refreshBoth(
        selected.provider.id,
        t("OAuth 账号 {{name}} 已删除。", {
          name: target.codex_oauth?.email_masked ?? target.name,
        }),
      );
    } catch (cause) {
      const msg =
        cause instanceof Error ? cause.message : t("删除 OAuth 账号失败。");
      setDeleteError(msg);
      props.onMessage(msg);
    } finally {
      setBusy(null);
    }
  };

  const updateStrategy = async (strategy: KeySelectionStrategy) => {
    if (!selected) return;
    setBusy("strategy");
    try {
      await updateProvider(props.settings, selected.provider.id, {
        key_selection_strategy: strategy,
      });
      await refreshBoth(selected.provider.id, t("账号调度方式已更新。"));
    } catch (cause) {
      props.onMessage(
        cause instanceof Error ? cause.message : t("更新调度方式失败。"),
      );
    } finally {
      setBusy(null);
    }
  };

  if (props.loading && props.items.length === 0) {
    return <LinearProgress aria-label={t("正在加载 OAuth 账号")} />;
  }

  const activeProvider = workspace?.provider ?? selected?.provider ?? null;
  const headerActions = selected ? (
    <Stack
      direction="row"
      sx={{ alignItems: "center", flexWrap: "wrap", gap: 1 }}
    >
      {codexProviders.length > 1 ? (
        <Select
          size="small"
          value={selected.provider.id}
          inputProps={{ "aria-label": t("Codex 上游") }}
          onChange={(event) => selectProvider(Number(event.target.value))}
          sx={{ height: 32, minWidth: 168, bgcolor: "background.paper" }}
        >
          {codexProviders.map((item) => (
            <MenuItem key={item.provider.id} value={item.provider.id}>
              {item.provider.name}
            </MenuItem>
          ))}
        </Select>
      ) : null}
      {accounts.length > 0 ? (
        <Button
          type="button"
          variant="outlined"
          disabled={busy !== null}
          onClick={() => void refreshAllQuotas()}
        >
          <RefreshOutlined fontSize="small" />
          {t("刷新全部余量")}
        </Button>
      ) : null}
      <Button
        type="button"
        disabled={busy !== null}
        onClick={() => openLogin(selected.provider.id, null)}
      >
        <LoginOutlined fontSize="small" />
        {t("登录新账号")}
      </Button>
    </Stack>
  ) : null;

  return (
    <Box sx={{ display: "grid", gap: 1.5, minWidth: 0 }}>
      {headerActions
        ? headerSlot
          ? createPortal(headerActions, headerSlot)
          : (
              <Box sx={{ display: "flex", justifyContent: "flex-end" }}>
                {headerActions}
              </Box>
            )
        : null}

      {codexProviders.length === 0 ? (
        <Box sx={{ display: "grid", gap: 2 }}>
          {createError ? (
            <Alert severity="error" role="alert" variant="outlined">
              <AlertTitle>{t("创建上游失败。")}</AlertTitle>
              {createError}
            </Alert>
          ) : null}
          <Paper
            variant="outlined"
            sx={{ py: 6, px: 2, textAlign: "center", borderRadius: 2 }}
          >
            <Typography variant="subtitle1">
              {t("尚无 Codex OAuth 上游")}
            </Typography>
            <Typography
              variant="body2"
              color="text.secondary"
              sx={{ mt: 0.75 }}
            >
              {t("创建默认上游后即可登录并管理 Codex 账号。")}
            </Typography>
            <Box sx={{ mt: 2 }}>
              <Button
                type="button"
                disabled={creatingProvider}
                onClick={() => void createAndLogin()}
              >
                <AddOutlined fontSize="small" aria-hidden="true" />
                {t(creatingProvider ? "创建中…" : "创建并登录")}
              </Button>
            </Box>
          </Paper>
        </Box>
      ) : selected && activeProvider ? (
        <Box sx={{ display: "grid", gap: 1.5, minWidth: 0 }}>
          <Box
            sx={{
              display: "flex",
              flexWrap: "wrap",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 1.5,
              minHeight: 34,
            }}
          >
            <Stack
              direction="row"
              sx={{ alignItems: "center", flexWrap: "wrap", gap: 1 }}
            >
              <Box
                component="span"
                aria-hidden="true"
                sx={{
                  width: 7,
                  height: 7,
                  borderRadius: "50%",
                  flexShrink: 0,
                  bgcolor:
                    selected.provider.routing_availability?.available &&
                    (!workspace || poolSummary.routable > 0)
                      ? "success.main"
                      : "warning.main",
                }}
              />
              <Typography
                component="h2"
                variant="body2"
                sx={{ fontWeight: 600 }}
              >
                {activeProvider.name}
              </Typography>
              {!selected.provider.routing_availability?.available ? (
                <Chip
                  color="warning"
                  label={t(
                    routingAvailabilityLabel(
                      selected.provider.routing_availability,
                    ),
                  )}
                />
              ) : null}
              {workspace ? (
                <Typography
                  variant="body2"
                  color="text.secondary"
                  sx={{ fontVariantNumeric: "tabular-nums" }}
                >
                  ·{" "}
                  {t("{{routable}} / {{total}} 参与路由", {
                    routable: poolSummary.routable,
                    total: poolSummary.total,
                  })}
                </Typography>
              ) : null}
              {poolSummary.avgCycle !== null ? (
                <Typography
                  variant="body2"
                  color="text.secondary"
                  sx={{ fontVariantNumeric: "tabular-nums" }}
                >
                  · {t("周期余量均值")}{" "}
                  <Box
                    component="span"
                    sx={{
                      fontWeight: 600,
                      color: quotaTextColor(poolSummary.avgCycle),
                    }}
                  >
                    {poolSummary.avgCycle}%
                  </Box>
                </Typography>
              ) : null}
            </Stack>

            {workspace && accounts.length > 0 ? (
              <Stack direction="row" sx={{ alignItems: "center", gap: 1 }}>
                <Typography
                  variant="caption"
                  color="text.secondary"
                  sx={{ whiteSpace: "nowrap" }}
                >
                  {t(accounts.length === 1 ? "多账号默认策略" : "账号调度")}
                </Typography>
                <Select
                  size="small"
                  disabled={busy !== null}
                  value={activeProvider.key_selection_strategy}
                  inputProps={{ "aria-label": t("账号调度方式") }}
                  onChange={(event) =>
                    void updateStrategy(
                      event.target.value as KeySelectionStrategy,
                    )
                  }
                  sx={{ height: 32, minWidth: 168, bgcolor: "background.paper" }}
                >
                  <MenuItem value="round_robin">
                    {t("按请求轮询（默认）")}
                  </MenuItem>
                  <MenuItem value="sticky_round_robin">
                    {t("按会话轮询（同会话复用）")}
                  </MenuItem>
                  <MenuItem value="quota_priority">
                    {t("按剩余额度优先")}
                  </MenuItem>
                  <MenuItem value="ordered">{t("主备顺序")}</MenuItem>
                  {activeProvider.key_selection_strategy === "weighted" ? (
                    <MenuItem value="weighted" disabled>
                      {t("加权分配（兼容旧配置）")}
                    </MenuItem>
                  ) : null}
                </Select>
                <Tooltip
                  describeChild
                  title={codexStrategyDescription(
                    activeProvider.key_selection_strategy,
                    t,
                  )}
                >
                  <IconButton
                    size="small"
                    aria-label={t("查看调度方式说明")}
                  >
                    <InfoOutlined
                      sx={{ fontSize: 16, color: "text.secondary" }}
                    />
                  </IconButton>
                </Tooltip>
              </Stack>
            ) : null}
          </Box>

          {detailsError ? (
            <Alert
              severity="error"
              action={
                <Button
                  size="small"
                  onClick={() => void reloadWorkspace(selected.provider.id)}
                >
                  {t("重试")}
                </Button>
              }
            >
              {detailsError}
            </Alert>
          ) : null}

          {!workspace && detailsLoading ? (
            <LinearProgress aria-label={t("正在加载 OAuth 账号")} />
          ) : workspace && accounts.length === 0 ? (
            <Paper
              variant="outlined"
              sx={{ py: 6, px: 3, textAlign: "center", borderRadius: 2 }}
            >
              <Typography variant="subtitle1">
                {t("尚未登录 Codex 账号")}
              </Typography>
              <Typography
                variant="body2"
                color="text.secondary"
                sx={{ mt: 0.75 }}
              >
                {t(
                  "登录一个账号后即可同步模型、查看余量并参与 Responses 路由。",
                )}
              </Typography>
              <Box sx={{ mt: 2.25 }}>
                <Button
                  type="button"
                  onClick={() => openLogin(selected.provider.id, null)}
                >
                  <LoginOutlined fontSize="small" />
                  {t("登录新账号")}
                </Button>
              </Box>
            </Paper>
          ) : workspace ? (
            <Paper
              variant="outlined"
              sx={{ borderRadius: 2, overflow: "hidden" }}
            >
              <TableContainer>
                <Table
                  size="small"
                  aria-label={t("Codex OAuth 账号列表")}
                  sx={{
                    minWidth: 840,
                    "& .MuiTableCell-root": {
                      py: 1.35,
                      px: 2,
                      verticalAlign: "middle",
                    },
                  }}
                >
                  <TableHead>
                    <TableRow>
                      <TableCell>{t("账号")}</TableCell>
                      <TableCell>{t("计划")}</TableCell>
                      <TableCell sx={{ width: 212 }}>{t("周期额度")}</TableCell>
                      <TableCell sx={{ width: 200 }}>
                        {t("5 小时限额")}
                      </TableCell>
                      <TableCell align="right">Credits</TableCell>
                      <TableCell align="right">{t("累计调用")}</TableCell>
                      <TableCell>{t("状态")}</TableCell>
                      <TableCell align="right">{t("操作")}</TableCell>
                    </TableRow>
                  </TableHead>
                  <TableBody>
                    {accounts.map((key) => {
                      const oauth = key.codex_oauth;
                      const rawPlan =
                        oauth?.plan_type ?? oauth?.quota?.plan_type ?? null;
                      const planLabel = formatPlan(rawPlan);
                      const proTier = isProTierCodexPlan(rawPlan);
                      const resolved = resolveCodexQuotaWindows(
                        oauth?.quota,
                        rawPlan,
                        t,
                      );
                      const usage = key.usage;
                      const displayName = oauth?.email_masked ?? key.name;
                      return (
                        <TableRow
                          key={key.id}
                          hover
                          onClick={() => setInspectedKeyId(key.id)}
                          sx={{ cursor: "pointer" }}
                        >
                          <TableCell>
                            <Stack
                              direction="row"
                              sx={{ alignItems: "center", gap: 1 }}
                            >
                              <Box
                                component="span"
                                aria-hidden="true"
                                sx={{
                                  width: 7,
                                  height: 7,
                                  borderRadius: "50%",
                                  flexShrink: 0,
                                  bgcolor: accountDotTone(key),
                                }}
                              />
                              <Box sx={{ minWidth: 0 }}>
                                <Typography
                                  variant="body2"
                                  sx={{
                                    fontWeight: 600,
                                    lineHeight: 1.35,
                                    whiteSpace: "nowrap",
                                  }}
                                >
                                  {displayName}
                                </Typography>
                                <Typography
                                  variant="caption"
                                  color="text.secondary"
                                  sx={{
                                    display: "block",
                                    fontFamily:
                                      "ui-monospace, SFMono-Regular, Consolas, monospace",
                                    fontSize: 11,
                                    lineHeight: 1.3,
                                  }}
                                >
                                  {oauth?.account_id_suffix ?? t("旧凭据")}
                                </Typography>
                              </Box>
                            </Stack>
                          </TableCell>
                          <TableCell sx={{ whiteSpace: "nowrap" }}>
                            {planLabel ? (
                              <Chip
                                color={proTier ? "primary" : "default"}
                                label={planLabel}
                                sx={{ height: 20, fontSize: 11.5 }}
                              />
                            ) : (
                              <Typography
                                variant="caption"
                                color="text.secondary"
                              >
                                —
                              </Typography>
                            )}
                          </TableCell>
                          <TableCell>
                            {resolved.cycleWindow ? (
                              <AlignedQuotaCell
                                label={resolved.cycleWindow.label}
                                window={resolved.cycleWindow.window}
                              />
                            ) : (
                              <Typography
                                variant="caption"
                                color="text.secondary"
                              >
                                —
                              </Typography>
                            )}
                          </TableCell>
                          <TableCell>
                            {resolved.shortWindow ? (
                              <AlignedQuotaCell
                                label={resolved.shortWindow.label}
                                window={resolved.shortWindow.window}
                              />
                            ) : resolved.isProTier ? (
                              <AlignedUnlimitedShortCell />
                            ) : (
                              <Typography
                                variant="caption"
                                color="text.secondary"
                              >
                                —
                              </Typography>
                            )}
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{
                              whiteSpace: "nowrap",
                              fontVariantNumeric: "tabular-nums",
                            }}
                          >
                            {formatCreditsCell(key, t)}
                          </TableCell>
                          <TableCell align="right" sx={{ whiteSpace: "nowrap" }}>
                            {usage && usage.request_count > 0 ? (
                              <Box sx={{ fontVariantNumeric: "tabular-nums" }}>
                                <Typography
                                  variant="body2"
                                  sx={{
                                    fontSize: 12.5,
                                    fontWeight: 500,
                                    lineHeight: 1.35,
                                  }}
                                >
                                  {t("{{count}} 成功", {
                                    count:
                                      usage.request_success.toLocaleString(),
                                  })}
                                  {usage.request_failed > 0
                                    ? ` · ${t("{{count}} 失败", {
                                        count:
                                          usage.request_failed.toLocaleString(),
                                      })}`
                                    : ""}
                                </Typography>
                                <Typography
                                  variant="caption"
                                  color="text.secondary"
                                  sx={{
                                    display: "block",
                                    fontSize: 11.5,
                                    lineHeight: 1.3,
                                  }}
                                >
                                  {formatCompactInteger(usage.total_tokens)} tok
                                </Typography>
                              </Box>
                            ) : (
                              <Typography
                                variant="caption"
                                color="text.secondary"
                              >
                                {t("暂无调用")}
                              </Typography>
                            )}
                          </TableCell>
                          <TableCell sx={{ whiteSpace: "nowrap" }}>
                            <Chip
                              color={accountChipColor(key)}
                              label={t(
                                routingAvailabilityLabel(
                                  key.routing_availability,
                                ),
                              )}
                            />
                          </TableCell>
                          <TableCell
                            align="right"
                            sx={{ whiteSpace: "nowrap" }}
                            onClick={(event) => event.stopPropagation()}
                          >
                            <Stack
                              direction="row"
                              sx={{
                                justifyContent: "flex-end",
                                alignItems: "center",
                                gap: 0.25,
                              }}
                            >
                              <Tooltip describeChild title={t("刷新余量")}>
                                <Box component="span">
                                  <IconButton
                                    size="small"
                                    disabled={busy === `quota-${key.id}`}
                                    aria-label={t("刷新 {{name}} 余量", {
                                      name: displayName,
                                    })}
                                    onClick={() => void refreshQuota(key)}
                                  >
                                    <RefreshOutlined fontSize="small" />
                                  </IconButton>
                                </Box>
                              </Tooltip>
                              <Button
                                type="button"
                                variant="text"
                                size="small"
                                sx={{ minWidth: 0, px: 1, fontSize: 12 }}
                                onClick={() => setInspectedKeyId(key.id)}
                              >
                                {t("详情")}
                              </Button>
                            </Stack>
                          </TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
              </TableContainer>
            </Paper>
          ) : null}
        </Box>
      ) : null}

      <AccountDetailDrawer
        item={inspectedKey}
        busy={busy}
        onClose={() => setInspectedKeyId(null)}
        onRefreshQuota={(key) => void refreshQuota(key)}
        onOpenModels={(key) => setModelAccount(key)}
        onRelogin={(key) => {
          if (selected) openLogin(selected.provider.id, key.id);
        }}
        onToggle={(key) => void toggleAccount(key)}
        onRequestDelete={(key) => {
          setDeleteError(null);
          setPendingDelete(key);
        }}
      />

      <Dialog
        open={modelAccount !== null}
        onClose={() => setModelAccount(null)}
        maxWidth="sm"
        fullWidth
        aria-labelledby="oauth-account-models-title"
      >
        <DialogTitle id="oauth-account-models-title">
          {t("模型限制")} ·{" "}
          {modelAccount?.codex_oauth?.email_masked ?? modelAccount?.name}
        </DialogTitle>
        <DialogContent>
          {modelAccount ? (
            <UpstreamKeyModels
              key={modelAccount.id}
              settings={props.settings}
              keyId={modelAccount.id}
              onChanged={() =>
                selected
                  ? refreshBoth(selected.provider.id)
                  : props.onRefresh()
              }
            />
          ) : null}
        </DialogContent>
        <DialogActions>
          <Button type="button" onClick={() => setModelAccount(null)}>
            {t("关闭")}
          </Button>
        </DialogActions>
      </Dialog>

      <Dialog
        open={pendingDelete !== null}
        maxWidth="xs"
        fullWidth
        aria-labelledby="oauth-page-delete-title"
        onClose={
          busy?.startsWith("delete-")
            ? undefined
            : () => {
                setDeleteError(null);
                setPendingDelete(null);
              }
        }
        slotProps={{
          transition: {
            onEntered: () => deleteCancelRef.current?.focus(),
          },
        }}
      >
        <DialogTitle id="oauth-page-delete-title">
          {t("删除 OAuth 账号")}
        </DialogTitle>
        <DialogContent sx={{ display: "grid", gap: 1.5 }}>
          {deleteError ? <Alert severity="error">{deleteError}</Alert> : null}
          <DialogContentText color="text.secondary">
            {t(
              "将移除 {{name}} 的凭据，该账号会立即退出路由。此操作不可撤销。",
              {
                name:
                  pendingDelete?.codex_oauth?.email_masked ??
                  pendingDelete?.name ??
                  "",
              },
            )}
          </DialogContentText>
        </DialogContent>
        <DialogActions>
          <Button
            ref={deleteCancelRef}
            autoFocus
            type="button"
            variant="outlined"
            size="small"
            disabled={busy?.startsWith("delete-")}
            onClick={() => {
              setDeleteError(null);
              setPendingDelete(null);
            }}
          >
            {t("取消")}
          </Button>
          <Button
            type="button"
            variant="contained"
            color="error"
            size="small"
            disabled={busy?.startsWith("delete-")}
            onClick={() => void confirmDeleteAccount()}
          >
            {t("删除")}
          </Button>
        </DialogActions>
      </Dialog>

      {pendingLogin ? (
        <CodexOAuthLoginDialog
          open
          attemptId={pendingLogin.attemptId}
          settings={props.settings}
          providerId={pendingLogin.providerId}
          replaceKeyId={pendingLogin.replaceKeyId}
          onClose={() => setPendingLogin(null)}
          onMessage={props.onMessage}
          onCompleted={async (session) => {
            await refreshBoth(
              pendingLogin.providerId,
              t(
                session.operation === "updated"
                  ? "Codex OAuth 账号已更新。"
                  : "Codex OAuth 账号已创建。",
              ),
            );
          }}
        />
      ) : null}
    </Box>
  );
}

/**
 * Locked 47px (18px / 5px / 16px) 3-row quota cell so adjacent Cycle & 5-Hour columns
 * always align label baselines, progress tracks, and reset captions to the exact pixel.
 */
function AlignedQuotaCell(props: { label: string; window: CodexQuotaWindow }) {
  const { t } = useI18n();
  const pct = Math.max(0, Math.min(100, props.window.remaining_percent));
  const tone = pct >= 50 ? "success" : pct >= 20 ? "warning" : "error";
  return (
    <Box
      sx={{
        display: "grid",
        gridTemplateRows: "18px 5px 16px",
        rowGap: 0.5,
        width: "100%",
        maxWidth: 184,
      }}
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          height: 18,
        }}
      >
        <Typography
          variant="caption"
          color="text.secondary"
          sx={{ lineHeight: "18px", whiteSpace: "nowrap" }}
        >
          {props.label}
        </Typography>
        <Typography
          variant="caption"
          sx={{
            lineHeight: "18px",
            fontWeight: 600,
            color: quotaTextColor(pct),
            fontVariantNumeric: "tabular-nums",
          }}
        >
          {Math.round(pct)}%
        </Typography>
      </Box>
      <LinearProgress
        variant="determinate"
        aria-label={props.label}
        value={pct}
        color={tone}
        sx={{ height: 5, alignSelf: "center" }}
      />
      <Typography
        variant="caption"
        color="text.secondary"
        sx={{
          fontSize: 11,
          lineHeight: "16px",
          height: 16,
          whiteSpace: "nowrap",
          overflow: "hidden",
          textOverflow: "ellipsis",
        }}
      >
        {props.window.reset_at_ms
          ? t("{{time}} 重置", { time: formatDateTime(props.window.reset_at_ms) })
          : t("无重置时间")}
      </Typography>
    </Box>
  );
}

/**
 * Matching 47px (18px / 5px / 16px) 3-row cell for Pro / Prolite plans that have
 * no 5-hour burst cap, keeping horizontal alignment locked with the Cycle Quota column.
 */
function AlignedUnlimitedShortCell() {
  const { t } = useI18n();
  return (
    <Box
      sx={{
        display: "grid",
        gridTemplateRows: "18px 5px 16px",
        rowGap: 0.5,
        width: "100%",
        maxWidth: 184,
      }}
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          height: 18,
        }}
      >
        <Typography
          variant="caption"
          color="text.disabled"
          sx={{ lineHeight: "18px", whiteSpace: "nowrap" }}
        >
          {t("5 小时额度")}
        </Typography>
        <Typography
          variant="caption"
          color="text.secondary"
          sx={{ lineHeight: "18px", fontWeight: 500, whiteSpace: "nowrap" }}
        >
          {t("不受限")}
        </Typography>
      </Box>
      <Box
        aria-hidden="true"
        sx={{
          height: 5,
          borderRadius: "6px",
          alignSelf: "center",
          bgcolor:
            "color-mix(in srgb, var(--mui-palette-text-primary) 7%, transparent)",
        }}
      />
      <Typography
        variant="caption"
        color="text.disabled"
        sx={{
          fontSize: 11,
          lineHeight: "16px",
          height: 16,
          whiteSpace: "nowrap",
          overflow: "hidden",
          textOverflow: "ellipsis",
        }}
      >
        {t("Pro 计划无 5h 限额")}
      </Typography>
    </Box>
  );
}

function AccountDetailDrawer(props: {
  item: UpstreamKeyMeta | null;
  busy: string | null;
  onClose: () => void;
  onRefreshQuota: (item: UpstreamKeyMeta) => void;
  onOpenModels: (item: UpstreamKeyMeta) => void;
  onRelogin: (item: UpstreamKeyMeta) => void;
  onToggle: (item: UpstreamKeyMeta) => void;
  onRequestDelete: (item: UpstreamKeyMeta) => void;
}) {
  const { t } = useI18n();
  const item = props.item;
  const oauth = item?.codex_oauth;
  const quota = oauth?.quota;
  const rawPlan = oauth?.plan_type ?? quota?.plan_type ?? null;
  const planLabel = formatPlan(rawPlan);
  const resolved = resolveCodexQuotaWindows(quota, rawPlan, t);
  const status = oauth?.auth_status ?? "reauth_required";
  const quotaBlocked = quota?.allowed === false;
  const displayName = oauth?.email_masked ?? item?.name ?? t("账号详情");

  return (
    <Drawer
      anchor="right"
      open={item !== null}
      onClose={props.onClose}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": displayName,
          sx: { width: { xs: "100%", sm: 460 }, maxWidth: "100%" },
        },
      }}
    >
      {item ? (
        <Box sx={{ display: "flex", flexDirection: "column", height: "100%" }}>
          <Box
            sx={{
              display: "flex",
              alignItems: "flex-start",
              justifyContent: "space-between",
              gap: 2,
              p: 2.5,
              borderBottom: 1,
              borderColor: "divider",
            }}
          >
            <Box sx={{ minWidth: 0 }}>
              <Stack
                direction="row"
                sx={{ alignItems: "center", flexWrap: "wrap", gap: 1 }}
              >
                <Typography component="h2" variant="subtitle1">
                  {displayName}
                </Typography>
                <Chip
                  color={accountChipColor(item)}
                  label={t(routingAvailabilityLabel(item.routing_availability))}
                />
              </Stack>
              <Typography
                variant="caption"
                color="text.secondary"
                sx={{
                  display: "block",
                  mt: 0.5,
                  fontFamily:
                    "ui-monospace, SFMono-Regular, Consolas, monospace",
                }}
              >
                {planLabel ?? "—"} · {oauth?.account_id_suffix ?? t("旧凭据")}
              </Typography>
            </Box>
            <IconButton aria-label={t("关闭")} onClick={props.onClose}>
              <CloseOutlined />
            </IconButton>
          </Box>

          <Box
            sx={{
              flex: 1,
              minHeight: 0,
              overflowY: "auto",
              p: 2.5,
              display: "grid",
              gap: 2.25,
              alignContent: "start",
            }}
          >
            {quotaBlocked ? (
              <Alert severity="warning" variant="outlined">
                <AlertTitle>{t("当前额度不可用")}</AlertTitle>
                {t("该账号会暂时退出路由；额度恢复后将自动重新参与。")}
              </Alert>
            ) : null}

            {oauth?.last_error ? (
              <Alert
                severity={status === "active" ? "warning" : "error"}
                variant="outlined"
              >
                <AlertTitle>{t("最近错误")}</AlertTitle>
                {oauth.last_error}
              </Alert>
            ) : null}

            {!quota ? (
              <Alert severity="info" variant="outlined">
                {t("尚无缓存余量，请手动刷新。")}
              </Alert>
            ) : resolved.activeWindows.length > 0 ? (
              <Box
                sx={{ display: "grid", gap: 1.25 }}
                aria-label={t("Codex 额度窗口")}
              >
                <Stack
                  direction="row"
                  sx={{
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 1,
                  }}
                >
                  <Typography variant="subtitle2">
                    {t("Codex 额度窗口")}
                  </Typography>
                  {resolved.isProTier && !resolved.shortWindow ? (
                    <Typography variant="caption" color="text.secondary">
                      {t("Pro 计划无 5h 限额")}
                    </Typography>
                  ) : null}
                </Stack>
                {resolved.activeWindows.map((entry) => (
                  <QuotaWindowRow
                    key={entry.label}
                    label={entry.label}
                    window={entry.window}
                  />
                ))}
              </Box>
            ) : null}

            <Box
              sx={{
                display: "grid",
                gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                gap: 1.5,
                p: 1.75,
                borderRadius: 1.5,
                border: "1px solid var(--mui-palette-divider)",
              }}
            >
              <DrawerMetaField
                label={t("订阅计划")}
                value={planLabel ?? "—"}
              />
              <DrawerMetaField
                label={t("Token 到期")}
                value={formatOptionalTimestamp(oauth?.token_expires_at_ms)}
              />
              <DrawerMetaField
                label={t("最近刷新")}
                value={formatOptionalTimestamp(oauth?.last_refresh_at_ms)}
              />
              <DrawerMetaField
                label={t("余量检查")}
                value={formatOptionalTimestamp(oauth?.quota_checked_at_ms)}
              />
              {item.usage && item.usage.request_count > 0 ? (
                <>
                  <DrawerMetaField
                    label={t("累计调用")}
                    value={`${t("{{count}} 成功", {
                      count: item.usage.request_success.toLocaleString(),
                    })} · ${t("{{count}} 失败", {
                      count: item.usage.request_failed.toLocaleString(),
                    })}`}
                  />
                  <DrawerMetaField
                    label={t("累计 Token")}
                    value={`${formatCompactInteger(item.usage.total_tokens)} tok`}
                  />
                </>
              ) : null}
              {quota ? <CreditsMeta credits={quota.credits} /> : null}
            </Box>

            <Stack direction="row" sx={{ flexWrap: "wrap", gap: 1 }}>
              <Button
                type="button"
                variant="outlined"
                disabled={props.busy === `quota-${item.id}`}
                onClick={() => props.onRefreshQuota(item)}
              >
                <RefreshOutlined fontSize="small" />
                {t("刷新余量")}
              </Button>
              <Button
                type="button"
                variant="outlined"
                onClick={() => props.onOpenModels(item)}
              >
                <TuneOutlined fontSize="small" />
                {t("模型限制")}
              </Button>
              <Button
                type="button"
                variant="outlined"
                onClick={() => props.onRelogin(item)}
              >
                <LoginOutlined fontSize="small" />
                {t("重新登录")}
              </Button>
              <Button
                type="button"
                variant="outlined"
                disabled={props.busy === `toggle-${item.id}`}
                onClick={() => props.onToggle(item)}
              >
                <PowerSettingsNewOutlined fontSize="small" />
                {t(item.enabled ? "禁用账号" : "启用账号")}
              </Button>
              <Button
                type="button"
                variant="outlined"
                color="error"
                disabled={props.busy === `delete-${item.id}`}
                onClick={() => props.onRequestDelete(item)}
              >
                <DeleteOutlined fontSize="small" />
                {t("删除")}
              </Button>
            </Stack>
          </Box>
        </Box>
      ) : null}
    </Drawer>
  );
}

function DrawerMetaField(props: { label: string; value: string }) {
  return (
    <Box sx={{ minWidth: 0 }}>
      <Typography variant="caption" color="text.secondary">
        {props.label}
      </Typography>
      <Typography
        variant="body2"
        sx={{
          mt: 0.25,
          fontVariantNumeric: "tabular-nums",
          overflowWrap: "anywhere",
        }}
      >
        {props.value}
      </Typography>
    </Box>
  );
}

function accountDotTone(item: UpstreamKeyMeta): string {
  if (!item.enabled) return "text.disabled";
  if (item.routing_availability?.available) return "success.main";
  const authStatus = item.codex_oauth?.auth_status;
  if (authStatus === "forbidden" || authStatus === "reauth_required") {
    return "error.main";
  }
  return "warning.main";
}

function accountChipColor(
  item: UpstreamKeyMeta,
): "success" | "warning" | "error" | "default" {
  if (!item.enabled) return "default";
  if (item.routing_availability?.available) return "success";
  const authStatus = item.codex_oauth?.auth_status;
  if (authStatus === "forbidden" || authStatus === "reauth_required") {
    return "error";
  }
  return "warning";
}

function formatCreditsCell(
  item: UpstreamKeyMeta,
  translate: (key: string) => string,
): string {
  const credits = item.codex_oauth?.quota?.credits;
  if (!credits) return "—";
  if (credits.unlimited) return translate("无限");
  if (credits.balance == null) return "—";
  return formatQuantity(credits.balance);
}

function formatOptionalTimestamp(value: number | null | undefined): string {
  return value ? formatDateTime(value) : "—";
}
