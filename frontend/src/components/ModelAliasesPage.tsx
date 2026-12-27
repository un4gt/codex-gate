import AddOutlined from "@mui/icons-material/AddOutlined";
import AltRouteOutlined from "@mui/icons-material/AltRouteOutlined";
import ArrowDownwardOutlined from "@mui/icons-material/ArrowDownwardOutlined";
import ArrowUpwardOutlined from "@mui/icons-material/ArrowUpwardOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import DeleteOutlined from "@mui/icons-material/DeleteOutlined";
import ExpandMoreOutlined from "@mui/icons-material/ExpandMoreOutlined";
import SearchOutlined from "@mui/icons-material/SearchOutlined";
import Accordion from "@mui/material/Accordion";
import AccordionDetails from "@mui/material/AccordionDetails";
import AccordionSummary from "@mui/material/AccordionSummary";
import Alert from "@mui/material/Alert";
import Autocomplete from "@mui/material/Autocomplete";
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
import InputAdornment from "@mui/material/InputAdornment";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Skeleton from "@mui/material/Skeleton";
import Stack from "@mui/material/Stack";
import Switch from "@mui/material/Switch";
import Table from "@mui/material/Table";
import TableBody from "@mui/material/TableBody";
import TableCell from "@mui/material/TableCell";
import TableContainer from "@mui/material/TableContainer";
import TableHead from "@mui/material/TableHead";
import TablePagination from "@mui/material/TablePagination";
import TableRow from "@mui/material/TableRow";
import TextField from "@mui/material/TextField";
import ToggleButton from "@mui/material/ToggleButton";
import ToggleButtonGroup from "@mui/material/ToggleButtonGroup";
import Typography from "@mui/material/Typography";
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";

import { resetModelRoutePolicy, saveModelRoutePolicy } from "@/lib/api";
import { formatDisplayedRows } from "@/lib/format";
import { useI18n } from "@/lib/i18n";
import {
  distinctUpstreamModelsForTargets,
  effectiveTargetModel,
  isValidWildcardModelName,
  isWildcardModelName,
  policyHasDistinctUpstreamModels,
  previewModelRoute,
  sortRouteTargets,
} from "@/lib/modelRouteMatch";
import type {
  ConnectionSettings,
  ModelRouteMode,
  ModelRoutePolicy,
  ModelRouteTarget,
  ProviderModelInventory,
  ProviderWorkspace,
} from "@/lib/types";
import { paginate, useListQuery } from "@/lib/useListQuery";
import { TableSkeleton } from "./console/TableSkeleton";

const NEW_RULE_KEY = "__new__";

function routeModeShortLabel(mode: ModelRouteMode): string {
  if (mode === "weighted") return "按权重";
  if (mode === "round_robin") return "按轮询";
  return "按顺序";
}

interface ModelAliasesPageProps {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  policies: ModelRoutePolicy[];
  inventory?: ProviderModelInventory[];
  loading?: boolean;
  error?: string | null;
  onRefresh: (message?: string) => Promise<void>;
}

interface TargetDraft {
  key: string;
  provider_id: number | "";
  upstream_model: string;
  weight: string;
  enabled: boolean;
}

function sortTargetsByPriority(targets: ModelRouteTarget[]): ModelRouteTarget[] {
  return sortRouteTargets(targets);
}

function weightSharePercent(weight: number, total: number): number {
  if (total <= 0) return 0;
  return Math.round((Math.max(1, weight) / total) * 100);
}

function effectiveUpstreamModel(
  target: Pick<ModelRouteTarget, "upstream_model">,
  modelName: string,
): string {
  return effectiveTargetModel(target, modelName);
}

function defaultFallbackPolicy(providers: ProviderWorkspace[]): ModelRoutePolicy {
  return {
    model_name: "*",
    enabled: true,
    mode: "ordered",
    sticky: true,
    failover: true,
    targets: providers.map(({ provider }, index) => ({
      provider_id: provider.id,
      enabled: true,
      priority: (index + 1) * 10,
      weight: 1,
    })),
  };
}

export function ModelAliasesPage(props: ModelAliasesPageProps) {
  const { t } = useI18n();
  const { params, update, filter, page, pageSize } = useListQuery();
  const [toggleBusy, setToggleBusy] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [previewQuery, setPreviewQuery] = useState("");

  const search = params.get("q") ?? "";
  const providerId = params.get("provider_id") ?? "";
  const activeRuleParam = params.get("rule");
  const prefillRequested = params.get("prefill") === "1";

  const providerMap = useMemo(
    () => new Map(props.providers.map((item) => [item.provider.id, item.provider])),
    [props.providers],
  );
  const inventory = useMemo(() => props.inventory ?? [], [props.inventory]);

  const defaultPolicy = useMemo(
    () =>
      props.policies.find((policy) => policy.model_name === "*") ??
      defaultFallbackPolicy(props.providers),
    [props.policies, props.providers],
  );

  const customPolicies = useMemo(
    () =>
      props.policies
        .filter((policy) => policy.model_name !== "*")
        .sort((left, right) => left.model_name.localeCompare(right.model_name)),
    [props.policies],
  );

  const filtered = useMemo(() => {
    const query = search.trim().toLowerCase();
    return customPolicies.filter((policy) => {
      if (
        providerId &&
        !policy.targets.some((target) => String(target.provider_id) === providerId)
      ) {
        return false;
      }
      if (!query) return true;
      if (policy.model_name.toLowerCase().includes(query)) return true;
      return policy.targets.some((target) => {
        const providerName =
          providerMap.get(target.provider_id)?.name.toLowerCase() ?? "";
        const upstreamModel = effectiveUpstreamModel(
          target,
          policy.model_name,
        ).toLowerCase();
        return providerName.includes(query) || upstreamModel.includes(query);
      });
    });
  }, [customPolicies, providerId, providerMap, search]);

  const selectedRule =
    activeRuleParam && activeRuleParam !== "*" && activeRuleParam !== NEW_RULE_KEY
      ? customPolicies.find((policy) => policy.model_name === activeRuleParam)
      : undefined;

  const isCreatingRule =
    activeRuleParam === NEW_RULE_KEY ||
    (Boolean(activeRuleParam) &&
      activeRuleParam !== "*" &&
      !selectedRule &&
      prefillRequested &&
      !props.loading &&
      !props.error);

  const prefillModelName =
    isCreatingRule && activeRuleParam && activeRuleParam !== NEW_RULE_KEY
      ? activeRuleParam
      : "";

  const closeDrawer = () => update({ rule: null, prefill: null }, true);

  const defaultActiveTargets = useMemo(
    () =>
      sortTargetsByPriority(defaultPolicy.targets).filter(
        (target) => target.enabled !== false,
      ),
    [defaultPolicy.targets],
  );
  const defaultTotalWeight = useMemo(
    () =>
      defaultActiveTargets.reduce(
        (sum, target) => sum + Math.max(1, target.weight),
        0,
      ),
    [defaultActiveTargets],
  );

  const routePreview = useMemo(
    () => previewModelRoute(previewQuery, customPolicies, defaultPolicy),
    [customPolicies, defaultPolicy, previewQuery],
  );

  const promoteTarget = async (
    policy: ModelRoutePolicy,
    targetIndex: number,
  ) => {
    if (toggleBusy) return;
    const sorted = sortTargetsByPriority(policy.targets);
    if (targetIndex <= 0 || targetIndex >= sorted.length) return;
    const chosen = sorted[targetIndex];
    if (chosen.enabled === false) return;
    const reordered = [
      chosen,
      ...sorted.filter((_, index) => index !== targetIndex),
    ].map((target, index) => ({
      ...target,
      priority: (index + 1) * 10,
    }));
    const providerName =
      providerMap.get(chosen.provider_id)?.name ??
      t("上游 #{{id}}", { id: chosen.provider_id });
    const mapped = chosen.upstream_model?.trim();
    const targetLabel =
      mapped && mapped !== policy.model_name
        ? `${providerName} → ${mapped}`
        : providerName;

    setToggleBusy(policy.model_name);
    setActionError(null);
    try {
      await saveModelRoutePolicy(props.settings, {
        ...policy,
        targets: reordered,
      });
      await props.onRefresh(
        t("已将 {{name}} 主用切换为 {{target}}。", {
          name: policy.model_name,
          target: targetLabel,
        }),
      );
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setToggleBusy(null);
    }
  };

  const toggleRuleEnabled = async (policy: ModelRoutePolicy, enabled: boolean) => {
    if (toggleBusy) return;
    setToggleBusy(policy.model_name);
    setActionError(null);
    try {
      await saveModelRoutePolicy(props.settings, {
        ...policy,
        enabled,
      });
      await props.onRefresh(
        t(enabled ? "规则 {{name}} 已启用。" : "规则 {{name}} 已停用。", {
          name: policy.model_name,
        }),
      );
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setToggleBusy(null);
    }
  };

  return (
    <Box sx={{ display: "grid", gap: 2, minWidth: 0 }}>
      {props.error ? (
        <Alert
          severity="error"
          action={
            <Button onClick={() => void props.onRefresh()}>{t("重试")}</Button>
          }
        >
          {props.error}
        </Alert>
      ) : null}
      {actionError ? (
        <Alert severity="error" onClose={() => setActionError(null)}>
          {actionError}
        </Alert>
      ) : null}

      <Paper
        variant="outlined"
        sx={{
          p: 2,
          borderRadius: 2,
          display: "flex",
          flexDirection: { xs: "column", sm: "row" },
          alignItems: { xs: "stretch", sm: "center" },
          justifyContent: "space-between",
          gap: 2,
        }}
      >
        <Box sx={{ display: "grid", gap: 0.75, minWidth: 0, flex: 1 }}>
          <Box
            sx={{
              display: "flex",
              alignItems: "center",
              flexWrap: "wrap",
              gap: 1,
            }}
          >
            <Typography component="h2" variant="h2">
              {t("默认路由")}
            </Typography>
            {props.loading && props.policies.length === 0 ? (
              <Skeleton variant="rounded" width={140} height={20} />
            ) : (
              <>
                <Chip
                  variant="filled"
                  label={t(routeModeShortLabel(defaultPolicy.mode))}
                  sx={{
                    height: 20,
                    borderRadius: "4px",
                    fontSize: 11,
                    bgcolor: "action.selected",
                    color: "text.secondary",
                    "& .MuiChip-label": { px: 0.75 },
                  }}
                />
                <Typography
                  variant="caption"
                  color={
                    defaultPolicy.sticky && defaultPolicy.failover
                      ? "text.secondary"
                      : "warning.main"
                  }
                >
                  {t(defaultPolicy.sticky ? "保持会话" : "不保持会话")} ·{" "}
                  {t(defaultPolicy.failover ? "故障切换" : "不自动切换")}
                </Typography>
              </>
            )}
          </Box>
          {props.loading && props.policies.length === 0 ? (
            <Skeleton variant="text" width={260} height={22} />
          ) : defaultActiveTargets.length > 0 ? (
            <Box
              sx={{
                display: "flex",
                alignItems: "center",
                flexWrap: "wrap",
                gap: 0.75,
                minWidth: 0,
              }}
            >
              {defaultActiveTargets.map((target, index) => {
                const provider = providerMap.get(target.provider_id);
                const name =
                  provider?.name ?? t("上游 #{{id}}", { id: target.provider_id });
                const share =
                  defaultPolicy.mode === "weighted"
                    ? ` ${weightSharePercent(target.weight, defaultTotalWeight)}%`
                    : "";
                return (
                  <Box
                    key={target.provider_id}
                    sx={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: 0.75,
                      minWidth: 0,
                    }}
                  >
                    {index > 0 ? (
                      <Typography
                        component="span"
                        variant="caption"
                        color="text.disabled"
                      >
                        {defaultPolicy.mode === "ordered" ? "→" : "·"}
                      </Typography>
                    ) : null}
                    <Chip
                      label={`${name}${share}`}
                      title={
                        provider && !provider.enabled
                          ? `${name} (${t("停用")})`
                          : `${name}${share}`
                      }
                      sx={{
                        height: 22,
                        fontSize: 12,
                        maxWidth: 220,
                        opacity: provider && !provider.enabled ? 0.55 : 1,
                      }}
                    />
                  </Box>
                );
              })}
            </Box>
          ) : (
            <Typography variant="caption" color="text.secondary">
              {t("暂未启用任何默认上游。")}
            </Typography>
          )}
          <Typography variant="caption" color="text.secondary">
            {t("未单独配置规则的模型按此分发；下方模型规则独立生效，不受默认路由限制。")}
          </Typography>
        </Box>
        <Button
          variant="outlined"
          disabled={props.loading || !!props.error}
          onClick={() => update({ rule: "*", prefill: null })}
          sx={{ flexShrink: 0, alignSelf: { xs: "flex-start", sm: "center" } }}
        >
          {t("编辑默认路由")}
        </Button>
      </Paper>

      <Stack spacing={1.25}>
        <Box>
          <Typography component="h2" variant="h2">
            {t("模型规则")}
          </Typography>
          <Typography
            variant="caption"
            color="text.secondary"
            sx={{ display: "block", mt: 0.25 }}
          >
            {t(
              "为指定模型、通配符（如 gpt-5*）或别名配置上游与多模型切换链；按顺序规则可直接点击备选一键切为主用。",
            )}
          </Typography>
        </Box>
        <Box
          sx={{
            display: "flex",
            alignItems: "center",
            flexWrap: "wrap",
            gap: 1.25,
          }}
        >
          <Box
            sx={{
              display: "flex",
              flexWrap: "wrap",
              gap: 1,
              flex: 1,
              minWidth: 0,
              "& .MuiInputBase-root": { height: 34, bgcolor: "background.paper" },
            }}
          >
            <TextField
              value={search}
              placeholder={t("搜索请求模型、上游或目标模型")}
              onChange={(event) => filter("q", event.target.value, true)}
              sx={{ flex: "1 1 220px", maxWidth: 320 }}
              slotProps={{
                input: {
                  startAdornment: (
                    <InputAdornment position="start">
                      <SearchOutlined fontSize="small" />
                    </InputAdornment>
                  ),
                },
                htmlInput: {
                  "aria-label": t("搜索请求模型、上游或目标模型"),
                },
              }}
            />
            <TextField
              value={previewQuery}
              placeholder={t("路由试算：输入模型名（如 gpt-5.4）")}
              onChange={(event) => setPreviewQuery(event.target.value)}
              sx={{ flex: "1 1 220px", maxWidth: 320 }}
              slotProps={{
                input: {
                  startAdornment: (
                    <InputAdornment position="start">
                      <AltRouteOutlined fontSize="small" />
                    </InputAdornment>
                  ),
                  ...(previewQuery
                    ? {
                        endAdornment: (
                          <InputAdornment position="end">
                            <IconButton
                              size="small"
                              aria-label={t("清空试算")}
                              onClick={() => setPreviewQuery("")}
                            >
                              <CloseOutlined fontSize="small" />
                            </IconButton>
                          </InputAdornment>
                        ),
                      }
                    : {}),
                },
                htmlInput: {
                  "aria-label": t("路由试算"),
                },
              }}
            />
          </Box>
          <Button
            variant="contained"
            disabled={props.loading || !!props.error}
            onClick={() => update({ rule: NEW_RULE_KEY, prefill: null })}
            sx={{ flexShrink: 0 }}
          >
            <AddOutlined fontSize="small" />
            {t("新增规则")}
          </Button>
        </Box>
        {routePreview ? (
          <Paper
            variant="outlined"
            sx={{
              p: 1.5,
              borderRadius: 2,
              display: "grid",
              gap: 0.75,
              bgcolor: "background.paper",
            }}
          >
            <Box
              sx={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                flexWrap: "wrap",
                gap: 1,
              }}
            >
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  flexWrap: "wrap",
                  gap: 0.75,
                }}
              >
                <Typography variant="body2" sx={{ fontWeight: 500 }}>
                  {routePreview.matchKind === "exact"
                    ? t("命中精确规则：{{name}}", {
                        name: routePreview.policy.model_name,
                      })
                    : routePreview.matchKind === "wildcard"
                      ? t("命中通配符规则：{{name}}", {
                          name: routePreview.policy.model_name,
                        })
                      : t("命中默认路由（*）")}
                </Typography>
                <Chip
                  size="small"
                  variant="filled"
                  label={t(routeModeShortLabel(routePreview.policy.mode))}
                  sx={{
                    height: 20,
                    borderRadius: "4px",
                    fontSize: 11,
                    bgcolor: "action.selected",
                    color: "text.secondary",
                    "& .MuiChip-label": { px: 0.75 },
                  }}
                />
                {!routePreview.ruleEnabled ? (
                  <Chip
                    size="small"
                    color="warning"
                    variant="outlined"
                    label={t("规则已停用")}
                    sx={{ height: 20, fontSize: 11 }}
                  />
                ) : null}
              </Box>
              <Button
                variant="text"
                size="small"
                sx={{ minWidth: 0, px: 1, fontSize: 12 }}
                onClick={() =>
                  update({
                    rule: routePreview.policy.model_name,
                    prefill: null,
                  })
                }
              >
                {t("编辑命中规则")}
              </Button>
            </Box>
            {routePreview.activeTargets.length > 0 ? (
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  flexWrap: "wrap",
                  gap: 0.75,
                }}
              >
                <Typography variant="caption" color="text.secondary">
                  {t("生效链路")}
                </Typography>
                {routePreview.activeTargets.map((item, index) => {
                  const providerName =
                    providerMap.get(item.target.provider_id)?.name ??
                    t("上游 #{{id}}", { id: item.target.provider_id });
                  const label = `${providerName} → ${item.upstreamModel}`;
                  return (
                    <Box
                      key={`${item.target.provider_id}:${item.upstreamModel}:${index}`}
                      sx={{
                        display: "inline-flex",
                        alignItems: "center",
                        gap: 0.75,
                      }}
                    >
                      {index > 0 ? (
                        <Typography
                          component="span"
                          variant="caption"
                          color="text.disabled"
                        >
                          {routePreview.policy.mode === "ordered" ? "→" : "·"}
                        </Typography>
                      ) : null}
                      <Chip
                        size="small"
                        color={index === 0 ? "primary" : "default"}
                        variant={index === 0 ? "filled" : "outlined"}
                        label={index === 0 ? `#1 ${label}` : label}
                        sx={{ height: 22, fontSize: 12 }}
                      />
                    </Box>
                  );
                })}
              </Box>
            ) : (
              <Typography variant="caption" color="warning.main">
                {t("无可用目标")}
              </Typography>
            )}
            {routePreview.standbyTargets.length > 0 ? (
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  flexWrap: "wrap",
                  gap: 0.75,
                }}
              >
                <Typography variant="caption" color="text.secondary">
                  {t("跨模型自动回退已关闭（仅作手动切换备选）：")}
                </Typography>
                {routePreview.standbyTargets.map((item, index) => {
                  const providerName =
                    providerMap.get(item.target.provider_id)?.name ??
                    t("上游 #{{id}}", { id: item.target.provider_id });
                  return (
                    <Chip
                      key={`standby:${item.target.provider_id}:${item.upstreamModel}:${index}`}
                      size="small"
                      variant="outlined"
                      label={`${providerName} → ${item.upstreamModel}`}
                      sx={{ height: 20, fontSize: 11.5, opacity: 0.72 }}
                    />
                  );
                })}
              </Box>
            ) : routePreview.hasDistinctModels &&
              routePreview.modelFallbackEnabled ? (
              <Typography variant="caption" color="primary.main">
                {t("跨模型自动回退已开启：主用不可用、限流或报错时将按顺位自动回退。")}
              </Typography>
            ) : null}
          </Paper>
        ) : null}
      </Stack>

      <Typography variant="caption" color="text.secondary">
        {t("{{count}} 条模型规则", { count: filtered.length })}
      </Typography>

      {providerId ? (
        <Alert
          severity="info"
          action={
            <Button onClick={() => filter("provider_id", "")}>
              {t("清除筛选")}
            </Button>
          }
        >
          {t("已按上游筛选")}
        </Alert>
      ) : null}

      {props.loading && props.policies.length === 0 ? (
        <TableSkeleton
          ariaLabel={t("正在加载模型规则")}
          rows={5}
          minWidth={680}
          columns={[
            { label: t("请求模型"), width: 220 },
            { label: t("转发目标") },
            { label: t("方式"), width: 108 },
            { label: t("状态"), width: 80 },
            { label: t("操作"), width: 72, align: "right", skeletonWidth: 42 },
          ]}
        />
      ) : filtered.length > 0 ? (
        <Paper variant="outlined" sx={{ borderRadius: 2, overflow: "hidden" }}>
          <TableContainer sx={{ borderRadius: 0 }}>
            <Table
              size="small"
              aria-label={t("模型规则")}
              sx={{
                minWidth: 680,
                tableLayout: "fixed",
                "& .MuiTableCell-root": { py: 1.35, px: 2.25 },
              }}
            >
              <TableHead>
                <TableRow>
                  {(
                    [
                      ["请求模型", 240, "left"],
                      ["转发目标", undefined, "left"],
                      ["方式", 140, "left"],
                      ["状态", 80, "center"],
                      ["操作", 72, "right"],
                    ] as const
                  ).map(([label, width, align]) => (
                    <TableCell
                      key={label}
                      align={align}
                      sx={{ width, whiteSpace: "nowrap" }}
                    >
                      {t(label)}
                    </TableCell>
                  ))}
                </TableRow>
              </TableHead>
              <TableBody>
                {paginate(filtered, page, pageSize).items.map((policy) => {
                  const targets = sortTargetsByPriority(policy.targets);
                  const activeTargets = targets.filter(
                    (target) => target.enabled !== false,
                  );
                  const totalWeight = activeTargets.reduce(
                    (sum, target) => sum + Math.max(1, target.weight),
                    0,
                  );
                  const ruleEnabled = policy.enabled !== false;
                  const modeLabel =
                    activeTargets.length <= 1
                      ? t("单目标")
                      : t(routeModeShortLabel(policy.mode));
                  const isPattern = isWildcardModelName(policy.model_name);
                  const hasDistinctModels =
                    policyHasDistinctUpstreamModels(policy);
                  const canQuickPromote =
                    policy.mode === "ordered" &&
                    activeTargets.length >= 2 &&
                    !props.error;
                  const primaryIndex = targets.findIndex(
                    (target) => target.enabled !== false,
                  );
                  return (
                    <TableRow key={policy.model_name} hover>
                      <TableCell
                        sx={{
                          fontSize: 13,
                          fontWeight: 500,
                          overflow: "hidden",
                        }}
                        title={policy.model_name}
                      >
                        <Box
                          sx={{
                            display: "flex",
                            alignItems: "center",
                            gap: 0.75,
                            minWidth: 0,
                          }}
                        >
                          <Typography
                            component="span"
                            variant="body2"
                            sx={{
                              fontSize: 13,
                              fontWeight: 500,
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            {policy.model_name}
                          </Typography>
                          {isPattern ? (
                            <Chip
                              size="small"
                              variant="outlined"
                              label={t("通配符")}
                              sx={{
                                height: 18,
                                fontSize: 10.5,
                                flexShrink: 0,
                                "& .MuiChip-label": { px: 0.625 },
                              }}
                            />
                          ) : null}
                        </Box>
                      </TableCell>
                      <TableCell sx={{ overflow: "hidden" }}>
                        {targets.length === 0 ? (
                          <Typography variant="caption" color="warning.main">
                            {t("无可用目标")}
                          </Typography>
                        ) : (
                          <Box
                            sx={{
                              display: "flex",
                              alignItems: "center",
                              gap: 0.5,
                              minWidth: 0,
                              flexWrap: "wrap",
                            }}
                          >
                            {targets.slice(0, 4).map((target, targetIndex) => {
                              const providerName =
                                providerMap.get(target.provider_id)?.name ??
                                t("上游 #{{id}}", { id: target.provider_id });
                              const mapped = target.upstream_model?.trim();
                              const baseLabel =
                                mapped && mapped !== policy.model_name
                                  ? `${providerName} → ${mapped}`
                                  : providerName;
                              const weightedLabel =
                                policy.mode === "weighted" &&
                                activeTargets.length >= 2 &&
                                target.enabled !== false
                                  ? `${baseLabel} · ${weightSharePercent(target.weight, totalWeight)}%`
                                  : baseLabel;
                              const isPrimary =
                                canQuickPromote && targetIndex === primaryIndex;
                              const canPromoteThis =
                                canQuickPromote &&
                                target.enabled !== false &&
                                targetIndex !== primaryIndex;
                              const chipLabel = isPrimary
                                ? `#1 ${weightedLabel}`
                                : weightedLabel;
                              return (
                                <Chip
                                  key={`${target.provider_id}:${mapped ?? ""}:${targetIndex}`}
                                  label={chipLabel}
                                  color={isPrimary ? "primary" : "default"}
                                  variant={
                                    isPrimary
                                      ? "filled"
                                      : canPromoteThis
                                        ? "outlined"
                                        : "filled"
                                  }
                                  clickable={canPromoteThis}
                                  disabled={
                                    canPromoteThis &&
                                    toggleBusy === policy.model_name
                                  }
                                  aria-label={
                                    canPromoteThis
                                      ? t("切为主用：{{label}}", {
                                          label: baseLabel,
                                        })
                                      : undefined
                                  }
                                  title={
                                    canPromoteThis
                                      ? t("点击一键切为主用：{{label}}", {
                                          label: baseLabel,
                                        })
                                      : chipLabel
                                  }
                                  onClick={
                                    canPromoteThis
                                      ? () =>
                                          void promoteTarget(
                                            policy,
                                            targetIndex,
                                          )
                                      : undefined
                                  }
                                  sx={{
                                    height: 22,
                                    fontSize: 12,
                                    maxWidth: 320,
                                    opacity: target.enabled === false ? 0.5 : 1,
                                  }}
                                />
                              );
                            })}
                            {targets.length > 4 ? (
                              <Typography
                                variant="caption"
                                color="text.secondary"
                                sx={{ whiteSpace: "nowrap", flexShrink: 0 }}
                              >
                                +{targets.length - 4}
                              </Typography>
                            ) : null}
                          </Box>
                        )}
                      </TableCell>
                      <TableCell sx={{ whiteSpace: "nowrap" }}>
                        <Typography variant="body2" sx={{ fontSize: 12.5 }}>
                          {modeLabel}
                        </Typography>
                        {hasDistinctModels ? (
                          <Typography
                            variant="caption"
                            color={
                              policy.model_fallback
                                ? "primary.main"
                                : "text.secondary"
                            }
                            component="div"
                            sx={{ fontSize: 11 }}
                          >
                            {t(
                              policy.model_fallback
                                ? "跨模型自动回退已开"
                                : "跨模型回退关",
                            )}
                          </Typography>
                        ) : null}
                        {!policy.sticky || (!policy.failover && activeTargets.length > 1) ? (
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            component="div"
                            sx={{ fontSize: 11 }}
                          >
                            {[
                              !policy.sticky ? t("不保持会话") : null,
                              !policy.failover && activeTargets.length > 1
                                ? t("不自动切换")
                                : null,
                            ]
                              .filter(Boolean)
                              .join(" · ")}
                          </Typography>
                        ) : null}
                      </TableCell>
                      <TableCell align="center">
                        <Switch
                          size="small"
                          checked={ruleEnabled}
                          disabled={
                            toggleBusy === policy.model_name || !!props.error
                          }
                          slotProps={{
                            input: {
                              role: "switch",
                              "aria-label": t("启用规则 {{name}}", {
                                name: policy.model_name,
                              }),
                            },
                          }}
                          onChange={(_, checked) =>
                            void toggleRuleEnabled(policy, checked)
                          }
                        />
                      </TableCell>
                      <TableCell align="right">
                        <Button
                          variant="text"
                          size="small"
                          sx={{ minWidth: 0, px: 1, fontSize: 12 }}
                          disabled={!!props.error}
                          onClick={() =>
                            update({ rule: policy.model_name, prefill: null })
                          }
                        >
                          {t("编辑")}
                        </Button>
                      </TableCell>
                    </TableRow>
                  );
                })}
              </TableBody>
            </Table>
          </TableContainer>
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
            count={filtered.length}
            page={Math.min(
              page - 1,
              Math.max(0, Math.ceil(filtered.length / pageSize) - 1),
            )}
            rowsPerPage={pageSize}
            rowsPerPageOptions={[25, 50, 100]}
            onPageChange={(_, next) => update({ page: String(next + 1) })}
            onRowsPerPageChange={(event) =>
              update({ page_size: event.target.value, page: null })
            }
            labelRowsPerPage={t("每页")}
            labelDisplayedRows={formatDisplayedRows}
            sx={{ borderTop: 1, borderColor: "divider" }}
          />
        </Paper>
      ) : !props.loading && !props.error ? (
        <Paper
          variant="outlined"
          sx={{ py: 6, px: 2, textAlign: "center", borderRadius: 2 }}
        >
          <Typography variant="subtitle1">
            {search.trim() || providerId
              ? t("未找到匹配的模型规则")
              : t("暂无模型规则")}
          </Typography>
          <Typography
            color="text.secondary"
            sx={{ mt: 1, maxWidth: 460, mx: "auto" }}
          >
            {search.trim() || providerId
              ? t("尝试放宽搜索条件，或新增一条模型规则。")
              : t(
                  "当前所有真实模型均按上方默认路由分发。需要添加模型别名或单独指定上游时，点击下方按钮新增。",
                )}
          </Typography>
          <Box sx={{ mt: 2, display: "flex", justifyContent: "center", gap: 1 }}>
            {search.trim() || providerId ? (
              <Button
                variant="outlined"
                onClick={() => update({ q: null, provider_id: null, page: null })}
              >
                {t("清除筛选")}
              </Button>
            ) : null}
            <Button
              variant="contained"
              onClick={() => update({ rule: NEW_RULE_KEY, prefill: null })}
            >
              <AddOutlined fontSize="small" />
              {t("新增规则")}
            </Button>
          </Box>
        </Paper>
      ) : null}

      {activeRuleParam === "*" ? (
        <DefaultRouteDrawer
          key={`default:${defaultPolicy.mode}:${defaultPolicy.sticky}:${defaultPolicy.failover}:${defaultPolicy.targets.map((target) => `${target.provider_id}:${target.priority}:${target.weight}`).join(",")}`}
          settings={props.settings}
          providers={props.providers}
          policy={defaultPolicy}
          onClose={closeDrawer}
          onSaved={async (message) => {
            await props.onRefresh(message);
            closeDrawer();
          }}
        />
      ) : activeRuleParam ? (
        props.loading && activeRuleParam !== NEW_RULE_KEY && !selectedRule ? (
          <StatusDrawer title={t("模型规则")} onClose={closeDrawer}>
            <CircularProgress size={24} />
          </StatusDrawer>
        ) : props.error || (!isCreatingRule && !selectedRule) ? (
          <StatusDrawer title={t("模型规则")} onClose={closeDrawer}>
            <Alert severity="warning">
              {props.error ?? t("未找到该模型规则。")}
            </Alert>
          </StatusDrawer>
        ) : (
          <RuleEditorDrawer
            key={
              selectedRule
                ? `edit:${selectedRule.model_name}`
                : `new:${prefillModelName}`
            }
            settings={props.settings}
            providers={props.providers}
            inventory={inventory}
            defaultPolicy={defaultPolicy}
            existingRuleNames={customPolicies.map((policy) => policy.model_name)}
            policy={selectedRule}
            prefillModelName={prefillModelName}
            onClose={closeDrawer}
            onSaved={async (message) => {
              await props.onRefresh(message);
              closeDrawer();
            }}
            onDeleted={async (message) => {
              await props.onRefresh(message);
              closeDrawer();
            }}
          />
        )
      ) : null}
    </Box>
  );
}

function StatusDrawer(props: {
  title: string;
  onClose: () => void;
  children: React.ReactNode;
}) {
  const { t } = useI18n();
  return (
    <Drawer
      anchor="right"
      open={true}
      onClose={props.onClose}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": props.title,
          sx: { width: { xs: "100%", sm: 560 }, maxWidth: "100%" },
        },
      }}
    >
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          gap: 2,
          px: 3,
          py: 2,
          borderBottom: 1,
          borderColor: "divider",
        }}
      >
        <Typography component="h2" variant="h2" sx={{ flex: 1 }}>
          {props.title}
        </Typography>
        <IconButton aria-label={t("关闭")} onClick={props.onClose}>
          <CloseOutlined />
        </IconButton>
      </Box>
      <Box sx={{ p: 3 }}>{props.children}</Box>
    </Drawer>
  );
}

function DefaultRouteDrawer(props: {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  policy: ModelRoutePolicy;
  onClose: () => void;
  onSaved: (message: string) => Promise<void>;
}) {
  const { t } = useI18n();
  const formId = useId();
  const [mode, setMode] = useState<ModelRouteMode>(props.policy.mode);
  const [sticky, setSticky] = useState(props.policy.sticky);
  const [failover, setFailover] = useState(props.policy.failover);
  const [rows, setRows] = useState(() => {
    const sortedTargets = sortTargetsByPriority(props.policy.targets);
    const activeIds = new Set<number>();
    const list: Array<{
      provider_id: number;
      included: boolean;
      weight: string;
    }> = [];
    for (const target of sortedTargets) {
      if (
        !props.providers.some((item) => item.provider.id === target.provider_id)
      ) {
        continue;
      }
      activeIds.add(target.provider_id);
      list.push({
        provider_id: target.provider_id,
        included: target.enabled !== false,
        weight: String(Math.max(1, target.weight)),
      });
    }
    for (const { provider } of props.providers) {
      if (!activeIds.has(provider.id)) {
        list.push({
          provider_id: provider.id,
          included: false,
          weight: "1",
        });
      }
    }
    return list;
  });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);

  const providerMap = useMemo(
    () => new Map(props.providers.map((item) => [item.provider.id, item.provider])),
    [props.providers],
  );
  const includedRows = rows.filter((row) => row.included);
  const excludedRows = rows.filter((row) => !row.included);
  const totalWeight = includedRows.reduce((sum, row) => {
    const parsed = Number(row.weight);
    return sum + (Number.isSafeInteger(parsed) && parsed >= 1 ? parsed : 1);
  }, 0);

  const toggleIncluded = (providerId: number, included: boolean) => {
    setRows((current) => {
      const target = current.find((row) => row.provider_id === providerId);
      if (!target) return current;
      const others = current.filter((row) => row.provider_id !== providerId);
      if (included) {
        const nextIncluded = [
          ...others.filter((row) => row.included),
          { ...target, included: true },
        ];
        const nextExcluded = others.filter((row) => !row.included);
        return [...nextIncluded, ...nextExcluded];
      }
      return [
        ...others.filter((row) => row.included),
        { ...target, included: false },
        ...others.filter((row) => !row.included),
      ];
    });
  };

  const moveIncluded = (index: number, delta: -1 | 1) => {
    setRows((current) => {
      const included = current.filter((row) => row.included);
      const excluded = current.filter((row) => !row.included);
      const targetIndex = index + delta;
      if (targetIndex < 0 || targetIndex >= included.length) return current;
      const next = [...included];
      const [moved] = next.splice(index, 1);
      next.splice(targetIndex, 0, moved);
      return [...next, ...excluded];
    });
  };

  const updateWeight = (providerId: number, weight: string) => {
    setRows((current) =>
      current.map((row) =>
        row.provider_id === providerId ? { ...row, weight } : row,
      ),
    );
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    setError(null);
    const targets: ModelRouteTarget[] = [];
    for (let index = 0; index < includedRows.length; index += 1) {
      const row = includedRows[index];
      const weight = mode === "weighted" ? Number(row.weight) : 1;
      if (
        mode === "weighted" &&
        (!Number.isSafeInteger(weight) || weight < 1 || weight > 2147483647)
      ) {
        setError(t("权重必须是正整数。"));
        return;
      }
      targets.push({
        provider_id: row.provider_id,
        enabled: true,
        priority: mode === "ordered" ? (index + 1) * 10 : 100,
        weight: mode === "weighted" ? weight : 1,
      });
    }
    setBusy(true);
    try {
      await saveModelRoutePolicy(props.settings, {
        model_name: "*",
        enabled: true,
        mode,
        sticky,
        failover,
        targets,
      });
      await props.onSaved(t("默认路由已保存。"));
    } catch (cause) {
      if (active.current) {
        setError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      if (active.current) setBusy(false);
    }
  };

  return (
    <Drawer
      anchor="right"
      open={true}
      onClose={() => {
        if (!busy) props.onClose();
      }}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": t("默认路由"),
          sx: {
            width: { xs: "100%", sm: 560 },
            maxWidth: "100%",
            display: "flex",
            flexDirection: "column",
          },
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
          <Typography component="h2" variant="h2">
            {t("默认路由")}
          </Typography>
          <Typography
            variant="caption"
            color="text.secondary"
            sx={{ display: "block", mt: 0.25 }}
          >
            {t("未单独配置规则的模型，按这里的上游自动分发。")}
          </Typography>
        </Box>
        <IconButton
          aria-label={t("关闭")}
          onClick={() => {
            if (!busy) props.onClose();
          }}
        >
          <CloseOutlined />
        </IconButton>
      </Box>

      <Box
        component="form"
        id={formId}
        onSubmit={(event) => void handleSubmit(event)}
        sx={{
          flex: 1,
          minHeight: 0,
          overflowY: "auto",
          p: { xs: 2, sm: 3 },
          display: "flex",
          flexDirection: "column",
          gap: 2.5,
        }}
      >
        {error ? <Alert severity="error">{error}</Alert> : null}

        <Stack spacing={0.75}>
          <Typography variant="subtitle2">{t("选路方式")}</Typography>
          <ToggleButtonGroup
            exclusive
            value={mode}
            disabled={busy}
            aria-label={t("选路方式")}
            onChange={(_, next: ModelRouteMode | null) => {
              if (next) setMode(next);
            }}
          >
            <ToggleButton value="ordered">{t("按顺序（主备）")}</ToggleButton>
            <ToggleButton value="round_robin">{t("按轮询（均衡）")}</ToggleButton>
            <ToggleButton value="weighted">{t("按权重（分流）")}</ToggleButton>
          </ToggleButtonGroup>
          <Typography variant="caption" color="text.secondary">
            {t(
              mode === "ordered"
                ? "从上到下依次尝试，优先使用排在前面的上游。"
                : mode === "round_robin"
                  ? "按确定顺序依次轮换参与的上游；开启「保持会话」时同会话固定在同一上游，关闭则同会话每次请求也跨上游轮询。"
                  : "按权重比例分流，数字越大分配的请求越多。",
            )}
          </Typography>
        </Stack>

        <Stack spacing={1}>
          <Typography variant="subtitle2">{t("参与默认路由的上游")}</Typography>
          {props.providers.length === 0 ? (
            <Paper variant="outlined" sx={{ p: 2, borderRadius: 2 }}>
              <Typography variant="body2" color="text.secondary">
                {t("暂未配置上游，请先在上游页添加上游。")}
              </Typography>
            </Paper>
          ) : (
            <Paper variant="outlined" sx={{ borderRadius: 2, overflow: "hidden" }}>
              {includedRows.map((row, index) => {
                const provider = providerMap.get(row.provider_id);
                const parsedWeight = Number(row.weight);
                const share = weightSharePercent(
                  Number.isSafeInteger(parsedWeight) && parsedWeight >= 1
                    ? parsedWeight
                    : 1,
                  totalWeight,
                );
                return (
                  <Box key={row.provider_id}>
                    {index > 0 ? <Divider /> : null}
                    <Box
                      sx={{
                        display: "flex",
                        alignItems: "center",
                        gap: 1,
                        px: 1.5,
                        py: 1,
                        minWidth: 0,
                      }}
                    >
                      <Checkbox
                        size="small"
                        checked={true}
                        disabled={busy}
                        slotProps={{
                          input: {
                            "aria-label": t("在默认路由中启用 {{name}}", {
                              name: provider?.name ?? String(row.provider_id),
                            }),
                          },
                        }}
                        onChange={(_, checked) =>
                          toggleIncluded(row.provider_id, checked)
                        }
                      />
                      {mode === "ordered" ? (
                        <Typography
                          variant="caption"
                          color={index === 0 ? "primary.main" : "text.secondary"}
                          sx={{
                            fontWeight: 600,
                            width: 44,
                            flexShrink: 0,
                            fontVariantNumeric: "tabular-nums",
                          }}
                        >
                          {index === 0 ? t("主用") : `#${index + 1}`}
                        </Typography>
                      ) : null}
                      <Box sx={{ flex: 1, minWidth: 0 }}>
                        <Typography
                          variant="body2"
                          sx={{ fontWeight: 500, overflowWrap: "anywhere" }}
                        >
                          {provider?.name ??
                            t("上游 #{{id}}", { id: row.provider_id })}
                        </Typography>
                        {provider && !provider.enabled ? (
                          <Typography variant="caption" color="warning.main">
                            {t("上游已停用")}
                          </Typography>
                        ) : null}
                      </Box>
                      {mode === "ordered" ? (
                        <Stack direction="row" spacing={0.25} sx={{ flexShrink: 0 }}>
                          <IconButton
                            aria-label={t("上移 {{name}}", {
                              name: provider?.name ?? String(row.provider_id),
                            })}
                            disabled={busy || index === 0}
                            onClick={() => moveIncluded(index, -1)}
                          >
                            <ArrowUpwardOutlined fontSize="small" />
                          </IconButton>
                          <IconButton
                            aria-label={t("下移 {{name}}", {
                              name: provider?.name ?? String(row.provider_id),
                            })}
                            disabled={busy || index === includedRows.length - 1}
                            onClick={() => moveIncluded(index, 1)}
                          >
                            <ArrowDownwardOutlined fontSize="small" />
                          </IconButton>
                        </Stack>
                      ) : (
                        <Stack
                          direction="row"
                          spacing={1}
                          sx={{ alignItems: "center", flexShrink: 0 }}
                        >
                          <TextField
                            type="number"
                            value={row.weight}
                            disabled={busy}
                            sx={{ width: 84 }}
                            slotProps={{
                              htmlInput: {
                                min: 1,
                                max: 2147483647,
                                step: 1,
                                "aria-label": t("{{name}} 权重", {
                                  name:
                                    provider?.name ?? String(row.provider_id),
                                }),
                              },
                            }}
                            onChange={(event) =>
                              updateWeight(row.provider_id, event.target.value)
                            }
                          />
                          <Typography
                            variant="caption"
                            color="text.secondary"
                            sx={{
                              width: 38,
                              textAlign: "right",
                              fontVariantNumeric: "tabular-nums",
                            }}
                          >
                            {share}%
                          </Typography>
                        </Stack>
                      )}
                    </Box>
                  </Box>
                );
              })}
              {excludedRows.map((row, index) => {
                const provider = providerMap.get(row.provider_id);
                return (
                  <Box key={row.provider_id}>
                    {includedRows.length > 0 || index > 0 ? <Divider /> : null}
                    <Box
                      sx={{
                        display: "flex",
                        alignItems: "center",
                        gap: 1,
                        px: 1.5,
                        py: 1,
                        opacity: 0.65,
                      }}
                    >
                      <Checkbox
                        size="small"
                        checked={false}
                        disabled={busy}
                        slotProps={{
                          input: {
                            "aria-label": t("在默认路由中启用 {{name}}", {
                              name: provider?.name ?? String(row.provider_id),
                            }),
                          },
                        }}
                        onChange={(_, checked) =>
                          toggleIncluded(row.provider_id, checked)
                        }
                      />
                      <Typography
                        variant="body2"
                        color="text.secondary"
                        sx={{ flex: 1, minWidth: 0, overflowWrap: "anywhere" }}
                      >
                        {provider?.name ??
                          t("上游 #{{id}}", { id: row.provider_id })}
                      </Typography>
                      <Typography variant="caption" color="text.secondary">
                        {t("未参与")}
                      </Typography>
                    </Box>
                  </Box>
                );
              })}
            </Paper>
          )}
        </Stack>

        <Stack spacing={1}>
          <Typography variant="subtitle2">{t("默认行为")}</Typography>
          <Paper variant="outlined" sx={{ px: 2, py: 1.25, borderRadius: 2 }}>
            <Stack divider={<Divider />} spacing={1}>
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 2,
                }}
              >
                <Box>
                  <Typography variant="body2" sx={{ fontWeight: 500 }}>
                    {t("保持会话")}
                  </Typography>
                  <Typography variant="caption" color="text.secondary">
                    {t(
                      "同一会话尽量复用上次命中的上游（该上游内若配置按请求轮询多 Key，仍会按请求轮换 Key）。",
                    )}
                  </Typography>
                </Box>
                <Switch
                  size="small"
                  checked={sticky}
                  disabled={busy}
                  slotProps={{
                    input: { role: "switch", "aria-label": t("保持会话") },
                  }}
                  onChange={(_, checked) => setSticky(checked)}
                />
              </Box>
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 2,
                }}
              >
                <Box>
                  <Typography variant="body2" sx={{ fontWeight: 500 }}>
                    {t("故障切换")}
                  </Typography>
                  <Typography variant="caption" color="text.secondary">
                    {t("当前上游失败时自动尝试下一个上游。")}
                  </Typography>
                </Box>
                <Switch
                  size="small"
                  checked={failover}
                  disabled={busy}
                  slotProps={{
                    input: { role: "switch", "aria-label": t("故障切换") },
                  }}
                  onChange={(_, checked) => setFailover(checked)}
                />
              </Box>
            </Stack>
          </Paper>
        </Stack>
      </Box>

      <Box
        sx={{
          display: "flex",
          justifyContent: "flex-end",
          gap: 1,
          px: 3,
          py: 2,
          borderTop: 1,
          borderColor: "divider",
        }}
      >
        <Button variant="outlined" disabled={busy} onClick={props.onClose}>
          {t("取消")}
        </Button>
        <Button
          variant="contained"
          type="submit"
          form={formId}
          loading={busy}
          disabled={busy}
        >
          {t("保存")}
        </Button>
      </Box>
    </Drawer>
  );
}

function RuleEditorDrawer(props: {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  inventory: ProviderModelInventory[];
  defaultPolicy: ModelRoutePolicy;
  existingRuleNames: string[];
  policy?: ModelRoutePolicy;
  prefillModelName: string;
  onClose: () => void;
  onSaved: (message: string) => Promise<void>;
  onDeleted: (message: string) => Promise<void>;
}) {
  const { t } = useI18n();
  const formId = useId();
  const nextKeyRef = useRef(1);
  const makeKey = () => `target-${nextKeyRef.current++}`;
  const editing = Boolean(props.policy);

  const [modelName, setModelName] = useState(
    props.policy?.model_name ?? props.prefillModelName,
  );
  const [mode, setMode] = useState<ModelRouteMode>(
    props.policy?.mode ?? "ordered",
  );
  const [enabled, setEnabled] = useState(props.policy?.enabled ?? true);
  const [sticky, setSticky] = useState(
    props.policy?.sticky ?? props.defaultPolicy.sticky,
  );
  const [failover, setFailover] = useState(
    props.policy?.failover ?? props.defaultPolicy.failover,
  );
  const [modelFallback, setModelFallback] = useState(
    Boolean(props.policy?.model_fallback),
  );
  const [targets, setTargets] = useState<TargetDraft[]>(() => {
    if (props.policy && props.policy.targets.length > 0) {
      return sortTargetsByPriority(props.policy.targets).map((target) => ({
        key: makeKey(),
        provider_id: target.provider_id,
        upstream_model:
          target.upstream_model &&
          target.upstream_model.trim() !== props.policy?.model_name
            ? target.upstream_model
            : "",
        weight: String(Math.max(1, target.weight)),
        enabled: target.enabled !== false,
      }));
    }
    if (props.prefillModelName) {
      const defaultOrder = new Map(
        sortTargetsByPriority(props.defaultPolicy.targets).map(
          (target, index) => [target.provider_id, index],
        ),
      );
      const matchingProviders = Array.from(
        new Set(
          props.inventory
            .filter(
              (item) =>
                item.upstream_model === props.prefillModelName && item.available,
            )
            .map((item) => item.provider_id),
        ),
      ).sort(
        (left, right) =>
          (defaultOrder.get(left) ?? Number.MAX_SAFE_INTEGER) -
          (defaultOrder.get(right) ?? Number.MAX_SAFE_INTEGER),
      );
      if (matchingProviders.length > 0) {
        return matchingProviders.map((provider_id) => ({
          key: makeKey(),
          provider_id,
          upstream_model: "",
          weight: "1",
          enabled: true,
        }));
      }
    }
    return [
      {
        key: makeKey(),
        provider_id:
          props.providers.length === 1 ? props.providers[0].provider.id : "",
        upstream_model: "",
        weight: "1",
        enabled: true,
      },
    ];
  });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);

  const knownModelNames = useMemo(
    () =>
      Array.from(
        new Set(props.inventory.map((item) => item.upstream_model)),
      ).sort((a, b) => a.localeCompare(b)),
    [props.inventory],
  );

  const inventoryByProvider = useMemo(() => {
    const map = new Map<number, ProviderModelInventory[]>();
    for (const item of props.inventory) {
      const list = map.get(item.provider_id);
      if (list) list.push(item);
      else map.set(item.provider_id, [item]);
    }
    for (const list of map.values()) {
      list.sort((left, right) => {
        const leftScore = Number(left.available && left.enabled);
        const rightScore = Number(right.available && right.enabled);
        if (leftScore !== rightScore) return rightScore - leftScore;
        return left.upstream_model.localeCompare(right.upstream_model);
      });
    }
    return map;
  }, [props.inventory]);

  const trimmedModelName = modelName.trim();
  const isPatternRule = isWildcardModelName(trimmedModelName);
  const hasModelMapping = targets.some((target) => {
    const mapped = target.upstream_model.trim();
    return Boolean(mapped && mapped !== trimmedModelName);
  });
  const distinctTargetModels = distinctUpstreamModelsForTargets(
    targets,
    trimmedModelName,
    true,
  );
  const hasDistinctUpstreamModels = distinctTargetModels.length >= 2;
  const primaryDraftModel = distinctTargetModels[0] ?? trimmedModelName;

  const selectedProviderIds = new Set(
    targets
      .map((target) => target.provider_id)
      .filter((id): id is number => typeof id === "number"),
  );

  const totalWeight = targets.reduce((sum, target) => {
    if (!target.enabled) return sum;
    const parsed = Number(target.weight);
    return sum + (Number.isSafeInteger(parsed) && parsed >= 1 ? parsed : 1);
  }, 0);

  const updateTarget = (key: string, patch: Partial<TargetDraft>) => {
    setTargets((current) =>
      current.map((target) =>
        target.key === key ? { ...target, ...patch } : target,
      ),
    );
  };

  const moveTarget = (index: number, delta: -1 | 1) => {
    setTargets((current) => {
      const nextIndex = index + delta;
      if (nextIndex < 0 || nextIndex >= current.length) return current;
      const next = [...current];
      const [moved] = next.splice(index, 1);
      next.splice(nextIndex, 0, moved);
      return next;
    });
  };

  const addTarget = () => {
    const firstUnused = props.providers.find(
      (item) => !selectedProviderIds.has(item.provider.id),
    );
    const lastSelectedProvider = [...targets]
      .reverse()
      .find((target) => typeof target.provider_id === "number")?.provider_id;
    const nextProviderId: number | "" = firstUnused
      ? firstUnused.provider.id
      : typeof lastSelectedProvider === "number"
        ? lastSelectedProvider
        : (props.providers[0]?.provider.id ?? "");
    setTargets((current) => [
      ...current,
      {
        key: makeKey(),
        provider_id: nextProviderId,
        upstream_model: "",
        weight: "1",
        enabled: true,
      },
    ]);
  };

  const removeTarget = (key: string) => {
    setTargets((current) =>
      current.length <= 1
        ? current
        : current.filter((target) => target.key !== key),
    );
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    setError(null);

    if (!trimmedModelName) {
      setError(t("请填写请求模型名。"));
      return;
    }
    if (trimmedModelName === "*") {
      setError(t("请求模型名不能为 *，请在默认路由中编辑。"));
      return;
    }
    if (!isValidWildcardModelName(trimmedModelName)) {
      setError(
        t("通配符规则不能仅包含 *，请至少包含前缀或字面字符（如 gpt-5*）。"),
      );
      return;
    }
    if (
      (!editing || trimmedModelName !== props.policy?.model_name) &&
      props.existingRuleNames.includes(trimmedModelName)
    ) {
      setError(t("已存在同名规则，请直接编辑现有规则或更换名称。"));
      return;
    }
    if (targets.length === 0) {
      setError(t("请至少配置一个转发目标。"));
      return;
    }

    const seenTargetKeys = new Set<string>();
    const payloadTargets: ModelRouteTarget[] = [];
    const effectiveMode: ModelRouteMode =
      targets.length >= 2 ? mode : "ordered";

    for (let index = 0; index < targets.length; index += 1) {
      const target = targets[index];
      if (typeof target.provider_id !== "number" || target.provider_id <= 0) {
        setError(t("请为每个转发目标选择上游。"));
        return;
      }
      const mapped = target.upstream_model.trim();
      if (mapped.includes("*")) {
        setError(
          t("上游模型不能包含通配符 *，请填写具体上游模型名或留空透传。"),
        );
        return;
      }
      const effectiveUpstream = mapped || trimmedModelName;
      const dedupeKey = `${target.provider_id}\0${effectiveUpstream}`;
      if (seenTargetKeys.has(dedupeKey)) {
        setError(t("同一条规则中不能重复配置相同的「上游 + 上游模型」组合。"));
        return;
      }
      seenTargetKeys.add(dedupeKey);
      const weight =
        effectiveMode === "weighted" ? Number(target.weight) : 1;
      if (
        effectiveMode === "weighted" &&
        (!Number.isSafeInteger(weight) || weight < 1 || weight > 2147483647)
      ) {
        setError(t("权重必须是正整数。"));
        return;
      }
      payloadTargets.push({
        provider_id: target.provider_id,
        upstream_model:
          mapped && mapped !== trimmedModelName ? mapped : undefined,
        enabled: target.enabled,
        priority: effectiveMode === "ordered" ? (index + 1) * 10 : 100,
        weight: effectiveMode === "weighted" ? weight : 1,
      });
    }

    setBusy(true);
    try {
      await saveModelRoutePolicy(props.settings, {
        previous_model_name: props.policy?.model_name,
        create_only: !editing,
        model_name: trimmedModelName,
        enabled,
        mode: effectiveMode,
        sticky,
        failover,
        ...(modelFallback
          ? { model_fallback: true }
          : props.policy?.model_fallback
            ? { model_fallback: false }
            : {}),
        targets: payloadTargets,
      });
      await props.onSaved(
        t(editing ? "规则 {{name}} 已更新。" : "规则 {{name}} 已创建。", {
          name: trimmedModelName,
        }),
      );
    } catch (cause) {
      if (active.current) {
        setError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      if (active.current) setBusy(false);
    }
  };

  const handleDelete = async () => {
    if (!props.policy || busy) return;
    setBusy(true);
    setError(null);
    try {
      await resetModelRoutePolicy(props.settings, props.policy.model_name);
      if (active.current) setConfirmDelete(false);
      await props.onDeleted(
        t("规则 {{name}} 已删除。", { name: props.policy.model_name }),
      );
    } catch (cause) {
      if (active.current) {
        setError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      if (active.current) setBusy(false);
    }
  };

  return (
    <Drawer
      anchor="right"
      open={true}
      onClose={() => {
        if (!busy) props.onClose();
      }}
      slotProps={{
        paper: {
          role: "dialog",
          "aria-modal": true,
          "aria-label": editing
            ? props.policy?.model_name ?? t("编辑规则")
            : t("新增规则"),
          sx: {
            width: { xs: "100%", sm: 620 },
            maxWidth: "100%",
            display: "flex",
            flexDirection: "column",
          },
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
          <Typography component="h2" variant="h2">
            {t(editing ? "编辑规则" : "新增规则")}
          </Typography>
          {props.policy ? (
            <Typography
              variant="caption"
              color="text.secondary"
              sx={{ display: "block", mt: 0.25, overflowWrap: "anywhere" }}
            >
              {props.policy.model_name}
            </Typography>
          ) : null}
        </Box>
        <IconButton
          aria-label={t("关闭")}
          onClick={() => {
            if (!busy) props.onClose();
          }}
        >
          <CloseOutlined />
        </IconButton>
      </Box>

      <Box
        component="form"
        id={formId}
        onSubmit={(event) => void handleSubmit(event)}
        sx={{
          flex: 1,
          minHeight: 0,
          overflowY: "auto",
          p: { xs: 2, sm: 3 },
          display: "flex",
          flexDirection: "column",
          gap: 2.5,
        }}
      >
        {error ? <Alert severity="error">{error}</Alert> : null}

        <Autocomplete
          freeSolo
          options={knownModelNames}
          value={modelName}
          inputValue={modelName}
          disabled={busy}
          onChange={(_, value) => setModelName(value ?? "")}
          onInputChange={(_, value) => setModelName(value)}
          renderInput={(params) => (
            <TextField
              {...params}
              name="model_name"
              label={t("请求模型名")}
              placeholder={t("例如 gpt-5 或自定义别名")}
              required
              helperText={t(
                "客户端请求中传来的 model 字段；支持精确模型、自定义别名或通配符（如 gpt-5*、claude-sonnet-*），精确规则优先于通配符。",
              )}
            />
          )}
        />

        <Stack spacing={1.25}>
          <Box
            sx={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 1,
              flexWrap: "wrap",
            }}
          >
            <Typography variant="subtitle2">{t("转发目标")}</Typography>
            {targets.length >= 2 ? (
              <ToggleButtonGroup
                exclusive
                value={mode}
                disabled={busy}
                aria-label={t("选路方式")}
                onChange={(_, next: ModelRouteMode | null) => {
                  if (next) setMode(next);
                }}
              >
                <ToggleButton value="ordered">{t("按顺序")}</ToggleButton>
                <ToggleButton value="round_robin">{t("按轮询")}</ToggleButton>
                <ToggleButton value="weighted">{t("按权重")}</ToggleButton>
              </ToggleButtonGroup>
            ) : null}
          </Box>

          <Stack spacing={1.25}>
            {targets.map((target, index) => {
              const providerInventory =
                typeof target.provider_id === "number"
                  ? inventoryByProvider.get(target.provider_id) ?? []
                  : [];
              const modelOptions = providerInventory.map(
                (item) => item.upstream_model,
              );
              const resolvedUpstream =
                target.upstream_model.trim() || trimmedModelName;
              const inventoryMatch = resolvedUpstream
                ? providerInventory.find(
                    (item) => item.upstream_model === resolvedUpstream,
                  )
                : undefined;
              let inventoryHint: string | null = null;
              if (
                typeof target.provider_id === "number" &&
                providerInventory.length > 0 &&
                resolvedUpstream &&
                !resolvedUpstream.includes("*")
              ) {
                if (!inventoryMatch) {
                  inventoryHint = t(
                    "该上游已同步库存中未找到「{{model}}」，请确认名称或先同步模型。",
                    { model: resolvedUpstream },
                  );
                } else if (!inventoryMatch.available) {
                  inventoryHint = t("该模型在此上游已下线。");
                } else if (!inventoryMatch.enabled) {
                  inventoryHint = t("该模型在此上游已停用。");
                }
              }

              const parsedWeight = Number(target.weight);
              const share = weightSharePercent(
                Number.isSafeInteger(parsedWeight) && parsedWeight >= 1
                  ? parsedWeight
                  : 1,
                totalWeight,
              );

              return (
                <Paper
                  key={target.key}
                  variant="outlined"
                  sx={{
                    p: 1.75,
                    borderRadius: 2,
                    display: "grid",
                    gap: 1.5,
                    opacity: target.enabled ? 1 : 0.72,
                  }}
                >
                  {targets.length >= 2 || !target.enabled ? (
                    <Box
                      sx={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: 1,
                      }}
                    >
                      <Stack
                        direction="row"
                        spacing={1}
                        sx={{ alignItems: "center" }}
                      >
                        <Typography
                          variant="caption"
                          color={
                            mode === "ordered" && index === 0
                              ? "primary.main"
                              : "text.secondary"
                          }
                          sx={{
                            fontWeight: 600,
                            fontVariantNumeric: "tabular-nums",
                          }}
                        >
                          {mode === "ordered"
                            ? index === 0
                              ? t("#1 主用")
                              : t("#{{index}} 备选", { index: index + 1 })
                            : t("目标 {{index}}", { index: index + 1 })}
                        </Typography>
                        {!target.enabled ? (
                          <Button
                            variant="text"
                            size="small"
                            disabled={busy}
                            sx={{ minWidth: 0, px: 0.75, fontSize: 11.5 }}
                            onClick={() =>
                              updateTarget(target.key, { enabled: true })
                            }
                          >
                            {t("已停用 · 点击恢复")}
                          </Button>
                        ) : null}
                      </Stack>
                      <Stack direction="row" spacing={0.25}>
                        {targets.length >= 2 && mode === "ordered" ? (
                          <>
                            <IconButton
                              aria-label={t("上移目标 {{index}}", {
                                index: index + 1,
                              })}
                              disabled={busy || index === 0}
                              onClick={() => moveTarget(index, -1)}
                            >
                              <ArrowUpwardOutlined fontSize="small" />
                            </IconButton>
                            <IconButton
                              aria-label={t("下移目标 {{index}}", {
                                index: index + 1,
                              })}
                              disabled={busy || index === targets.length - 1}
                              onClick={() => moveTarget(index, 1)}
                            >
                              <ArrowDownwardOutlined fontSize="small" />
                            </IconButton>
                          </>
                        ) : null}
                        {targets.length > 1 ? (
                          <IconButton
                            aria-label={t("移除目标 {{index}}", {
                              index: index + 1,
                            })}
                            disabled={busy}
                            onClick={() => removeTarget(target.key)}
                          >
                            <DeleteOutlined fontSize="small" />
                          </IconButton>
                        ) : null}
                      </Stack>
                    </Box>
                  ) : null}

                  <Box
                    sx={{
                      display: "grid",
                      gridTemplateColumns: {
                        xs: "1fr",
                        sm: "minmax(0, 4fr) minmax(0, 8fr)",
                      },
                      gap: 1.5,
                      alignItems: "start",
                    }}
                  >
                    <TextField
                      select
                      label={t("上游")}
                      value={target.provider_id}
                      required
                      disabled={busy}
                      onChange={(event) => {
                        const raw = event.target.value;
                        updateTarget(target.key, {
                          provider_id: raw === "" ? "" : Number(raw),
                        });
                      }}
                    >
                      {typeof target.provider_id === "number" &&
                      !props.providers.some(
                        (item) => item.provider.id === target.provider_id,
                      ) ? (
                        <MenuItem value={target.provider_id}>
                          {t("上游 #{{id}}", { id: target.provider_id })}
                        </MenuItem>
                      ) : null}
                      {props.providers.map(({ provider }) => (
                        <MenuItem key={provider.id} value={provider.id}>
                          {provider.name}
                        </MenuItem>
                      ))}
                    </TextField>

                    <Autocomplete
                      freeSolo
                      options={modelOptions}
                      value={target.upstream_model}
                      inputValue={target.upstream_model}
                      disabled={busy}
                      onChange={(_, value) =>
                        updateTarget(target.key, {
                          upstream_model: value ?? "",
                        })
                      }
                      onInputChange={(_, value) =>
                        updateTarget(target.key, { upstream_model: value })
                      }
                      renderInput={(params) => (
                        <TextField
                          {...params}
                          label={t("上游模型")}
                          placeholder={
                            isPatternRule
                              ? t("留空则透传客户端请求的原始模型名")
                              : trimmedModelName
                                ? t("留空则同名（{{name}}）", {
                                    name: trimmedModelName,
                                  })
                                : t("留空则与请求名一致")
                          }
                          helperText={inventoryHint}
                          slotProps={{
                            ...params.slotProps,
                            ...(inventoryHint
                              ? {
                                  formHelperText: {
                                    sx: { color: "warning.main" },
                                  },
                                }
                              : {}),
                          }}
                        />
                      )}
                    />
                  </Box>

                  {targets.length >= 2 && mode === "weighted" ? (
                    <Stack
                      direction="row"
                      spacing={1.25}
                      sx={{ alignItems: "center" }}
                    >
                      <TextField
                        label={t("权重")}
                        type="number"
                        value={target.weight}
                        disabled={busy}
                        sx={{ width: 120 }}
                        slotProps={{
                          htmlInput: { min: 1, max: 2147483647, step: 1 },
                        }}
                        onChange={(event) =>
                          updateTarget(target.key, {
                            weight: event.target.value,
                          })
                        }
                      />
                      <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{ fontVariantNumeric: "tabular-nums" }}
                      >
                        {t("预计分流 {{percent}}%", { percent: share })}
                      </Typography>
                    </Stack>
                  ) : null}
                </Paper>
              );
            })}
          </Stack>

          <Box
            sx={{
              display: "flex",
              alignItems: "center",
              flexWrap: "wrap",
              gap: 1.5,
            }}
          >
            <Button
              variant="outlined"
              disabled={busy || props.providers.length === 0}
              onClick={addTarget}
            >
              <AddOutlined fontSize="small" />
              {t("添加备选目标")}
            </Button>
            <Typography variant="caption" color="text.secondary">
              {t("可在同一上游下添加多个不同模型（如 gpt-5.4 与 gpt-5.3）。")}
            </Typography>
          </Box>
        </Stack>

        {hasDistinctUpstreamModels || modelFallback ? (
          <Paper variant="outlined" sx={{ px: 2, py: 1.25, borderRadius: 2 }}>
            <Box
              sx={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 2,
              }}
            >
              <Box>
                <Typography variant="body2" sx={{ fontWeight: 500 }}>
                  {t("跨模型自动回退")}
                </Typography>
                <Typography variant="caption" color="text.secondary">
                  {mode === "ordered"
                    ? modelFallback
                      ? t(
                          "已开启：主用模型（{{primary}}）不可用、限流或报错时，将自动按顺位回退到后续备选模型（支持同上游切模型）。",
                          { primary: primaryDraftModel || trimmedModelName },
                        )
                      : t(
                          "默认关闭：仅使用主用模型（{{primary}}），其他备选模型仅用于一键切换，不会自动降级。",
                          { primary: primaryDraftModel || trimmedModelName },
                        )
                    : modelFallback
                      ? t(
                          "已开启：故障或限流时允许自动回退到规则中的其他备选模型（支持同上游切模型）。",
                        )
                      : t(
                          "默认关闭：故障重试仅在同模型目标间切换，不会自动跨模型降级。",
                        )}
                </Typography>
              </Box>
              <Switch
                size="small"
                checked={modelFallback}
                disabled={busy}
                slotProps={{
                  input: {
                    role: "switch",
                    "aria-label": t("跨模型自动回退"),
                  },
                }}
                onChange={(_, checked) => setModelFallback(checked)}
              />
            </Box>
          </Paper>
        ) : null}

        <Paper variant="outlined" sx={{ px: 2, py: 1.25, borderRadius: 2 }}>
          <Box
            sx={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 2,
            }}
          >
            <Box>
              <Typography variant="body2" sx={{ fontWeight: 500 }}>
                {t("启用此规则")}
              </Typography>
              <Typography variant="caption" color="text.secondary">
                {t(
                  hasModelMapping
                    ? "停用后，客户端将无法通过此别名调用。"
                    : "停用后，该模型将回退使用默认路由。",
                )}
              </Typography>
            </Box>
            <Switch
              size="small"
              checked={enabled}
              disabled={busy}
              slotProps={{
                input: { role: "switch", "aria-label": t("启用此规则") },
              }}
              onChange={(_, checked) => setEnabled(checked)}
            />
          </Box>
        </Paper>

        <Accordion defaultExpanded={!sticky || !failover}>
          <AccordionSummary expandIcon={<ExpandMoreOutlined fontSize="small" />}>
            <Box
              sx={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                gap: 1.5,
                flex: 1,
                pr: 1,
              }}
            >
              <Box component="span">{t("高级选项")}</Box>
              <Typography
                variant="caption"
                color={
                  sticky && failover ? "text.secondary" : "warning.main"
                }
                sx={{ fontWeight: 400 }}
              >
                {t(sticky ? "保持会话" : "不保持会话")} ·{" "}
                {t(failover ? "故障切换" : "不自动切换")}
              </Typography>
            </Box>
          </AccordionSummary>
          <AccordionDetails>
            <Stack divider={<Divider />} spacing={1}>
              <FormControlLabel
                sx={{
                  m: 0,
                  justifyContent: "space-between",
                  width: "100%",
                }}
                labelPlacement="start"
                label={
                  <Box>
                    <Typography variant="body2" sx={{ fontWeight: 500 }}>
                      {t("保持会话")}
                    </Typography>
                    <Typography variant="caption" color="text.secondary">
                      {t("同一会话尽量复用上次命中的上游。")}
                    </Typography>
                  </Box>
                }
                control={
                  <Switch
                    size="small"
                    checked={sticky}
                    disabled={busy}
                    onChange={(_, checked) => setSticky(checked)}
                  />
                }
              />
              <FormControlLabel
                sx={{
                  m: 0,
                  justifyContent: "space-between",
                  width: "100%",
                }}
                labelPlacement="start"
                label={
                  <Box>
                    <Typography variant="body2" sx={{ fontWeight: 500 }}>
                      {t("故障切换")}
                    </Typography>
                    <Typography variant="caption" color="text.secondary">
                      {t("当前上游失败时自动尝试下一个上游目标。")}
                    </Typography>
                  </Box>
                }
                control={
                  <Switch
                    size="small"
                    checked={failover}
                    disabled={busy}
                    onChange={(_, checked) => setFailover(checked)}
                  />
                }
              />
            </Stack>
          </AccordionDetails>
        </Accordion>
      </Box>

      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          px: 3,
          py: 2,
          borderTop: 1,
          borderColor: "divider",
        }}
      >
        <Box>
          {editing ? (
            <Button
              variant="text"
              color="error"
              disabled={busy}
              onClick={() => setConfirmDelete(true)}
            >
              <DeleteOutlined fontSize="small" />
              {t("删除规则")}
            </Button>
          ) : null}
        </Box>
        <Stack direction="row" spacing={1}>
          <Button variant="outlined" disabled={busy} onClick={props.onClose}>
            {t("取消")}
          </Button>
          <Button
            variant="contained"
            type="submit"
            form={formId}
            loading={busy}
            disabled={busy}
          >
            {t("保存")}
          </Button>
        </Stack>
      </Box>

      <Dialog
        open={confirmDelete}
        onClose={busy ? undefined : () => setConfirmDelete(false)}
        aria-label={t("确认删除规则 {{name}}？", {
          name: props.policy?.model_name ?? "",
        })}
      >
        <DialogTitle>
          {t("确认删除规则 {{name}}？", {
            name: props.policy?.model_name ?? "",
          })}
        </DialogTitle>
        <DialogContent>
          {error ? (
            <Alert severity="error" sx={{ mb: 1.5 }}>
              {error}
            </Alert>
          ) : null}
          <DialogContentText>
            {t(
              "删除后，该名称将不再按此规则转发（真实模型会恢复默认路由，不会影响上游模型库存）。",
            )}
          </DialogContentText>
        </DialogContent>
        <DialogActions>
          <Button
            autoFocus
            variant="outlined"
            disabled={busy}
            onClick={() => setConfirmDelete(false)}
          >
            {t("取消")}
          </Button>
          <Button
            color="error"
            loading={busy}
            onClick={() => void handleDelete()}
          >
            {t("确认删除")}
          </Button>
        </DialogActions>
      </Dialog>
    </Drawer>
  );
}
