import AddOutlined from "@mui/icons-material/AddOutlined";
import CloseOutlined from "@mui/icons-material/CloseOutlined";
import RefreshCw from "@mui/icons-material/RefreshOutlined";
import Search from "@mui/icons-material/SearchOutlined";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogContentText from "@mui/material/DialogContentText";
import DialogTitle from "@mui/material/DialogTitle";
import Drawer from "@mui/material/Drawer";
import IconButton from "@mui/material/IconButton";
import Stack from "@mui/material/Stack";
import TablePagination from "@mui/material/TablePagination";
import { useId,useMemo,useState,type FormEvent } from "react";
import { Link,Navigate,useLocation } from "react-router";
import { ModelIdentity } from "./console/ModelIdentity";
import { TableSkeleton } from "./console/TableSkeleton";

import { usePageHeaderSlot } from "@/App";
import { formatDisplayedRows } from "@/lib/format";
import {
addProviderModels,
deleteProviderModel,
loadConsolePreferences,
loadGatewayModelPolicies,
loadModelRoutePolicies,
loadPrices,
loadProviderModelInventory,
updateGatewayModelPolicy,
updateProviderModel,
} from "@/lib/api";
import { useI18n } from "@/lib/i18n";
import {
aggregateModels,
effectivePrice,
summarizeRate,
type ModelSummary,
} from "@/lib/modelCatalog";
import type {
ConnectionSettings,
ConsolePreferences,
GatewayModelPolicy,
ModelPrice,
ProviderModelInventory,
ProviderWorkspace,
} from "@/lib/types";
import { paginate,useListQuery } from "@/lib/useListQuery";
import { useRemoteResource } from "@/lib/useRemoteResource";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import Checkbox from "@mui/material/Checkbox";
import Chip from "@mui/material/Chip";
import CircularProgress from "@mui/material/CircularProgress";
import FormControl from "@mui/material/FormControl";
import FormControlLabel from "@mui/material/FormControlLabel";
import InputAdornment from "@mui/material/InputAdornment";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Select from "@mui/material/Select";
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
import { ModelAliasesPage } from "./ModelAliasesPage";
import { PriceCardDetails, PriceEditorDrawer } from "./PriceEditor";
import { PricesPage } from "./PricesPage";

interface ModelsPageProps {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  refreshKey?: number;
  onMessage: (message: string) => void;
}

export function ModelsPage(props: ModelsPageProps) {
  const { t } = useI18n();
  const headerSlot = usePageHeaderSlot();
  const { pathname } = useLocation();
  const { params } = useListQuery();
  const inventory = useRemoteResource(
    props.settings,
    loadProviderModelInventory,
    props.refreshKey,
  );
  const policies = useRemoteResource(
    props.settings,
    loadGatewayModelPolicies,
    props.refreshKey,
  );
  const preferences = useRemoteResource(
    props.settings,
    loadConsolePreferences,
    props.refreshKey,
  );
  const prices = useRemoteResource(
    props.settings,
    loadPrices,
    props.refreshKey,
  );
  const routePolicies = useRemoteResource(
    props.settings,
    loadModelRoutePolicies,
    props.refreshKey,
  );
  const tab = pathname.endsWith("/prices")
    ? "prices"
    : pathname.endsWith("/aliases")
      ? "aliases"
      : "inventory";
  const providerQuery = params.get("provider_id")
    ? `?provider_id=${encodeURIComponent(params.get("provider_id")!)}`
    : "";
  const refreshPrices = async (message?: string) => {
    await Promise.all([prices.reload(), inventory.reload()]);
    if (message) props.onMessage(message);
  };
  const refreshRoutePolicies = async (message?: string) => {
    await Promise.all([
      routePolicies.reload(),
      inventory.reload(),
      prices.reload(),
    ]);
    if (message) props.onMessage(message);
  };
  const refresh = () =>
    tab === "prices"
      ? prices.reload()
      : tab === "aliases"
        ? Promise.all([routePolicies.reload(), inventory.reload()])
        : Promise.all([
            inventory.reload(),
            policies.reload(),
            preferences.reload(),
            prices.reload(),
          ]);
  const refreshing =
    tab === "prices"
      ? prices.loading
      : tab === "aliases"
        ? routePolicies.loading || inventory.loading
        : inventory.loading ||
          policies.loading ||
          preferences.loading ||
          prices.loading;
  if (
    !["/models", "/models/", "/models/aliases", "/models/prices"].includes(
      pathname,
    )
  )
    return <Navigate to={`/models${providerQuery}`} replace />;
  const refreshButton = (
    <Button
      variant="outlined"
      disabled={refreshing}
      onClick={() => void refresh()}
      sx={{ flexShrink: 0 }}
    >
      <RefreshCw fontSize="small" />
      {t("刷新")}
    </Button>
  );
  return (
    <Box sx={{ display: "grid", gap: 1.5, minWidth: 0 }}>
      {headerSlot ? createPortal(refreshButton, headerSlot) : null}
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 1,
          minWidth: 0,
          borderBottom: 1,
          borderColor: "divider",
        }}
      >
        <Tabs
          value={tab}
          variant="scrollable"
          scrollButtons="auto"
          aria-label={t("模型中心")}
          sx={{ minWidth: 0, minHeight: 38, "& .MuiTab-root": { minHeight: 38, py: 0.75 } }}
        >
          <Tab
            value="inventory"
            label={t("模型列表")}
            component={Link}
            to={`/models${providerQuery}`}
          />
          <Tab
            value="aliases"
            label={t("路由规则")}
            component={Link}
            to={`/models/aliases${providerQuery}`}
          />
          <Tab
            value="prices"
            label={t("价格管理")}
            component={Link}
            to={`/models/prices${providerQuery}`}
          />
        </Tabs>
        {!headerSlot ? refreshButton : null}
      </Box>
      {tab === "prices" ? (
        <PricesPage
          settings={props.settings}
          providers={props.providers}
          items={prices.data ?? []}
          loading={prices.loading}
          error={prices.error}
          onRefresh={refreshPrices}
          onMessage={props.onMessage}
        />
      ) : tab === "aliases" ? (
        <ModelAliasesPage
          settings={props.settings}
          providers={props.providers}
          policies={routePolicies.data ?? []}
          inventory={inventory.data ?? []}
          loading={routePolicies.loading}
          error={routePolicies.error}
          onRefresh={refreshRoutePolicies}
        />
      ) : (
        <ModelInventory
          {...props}
          inventory={inventory}
          policies={policies}
          preferences={preferences}
          prices={prices}
          onPricesRefresh={refreshPrices}
        />
      )}
    </Box>
  );
}

type Resource<T> = ReturnType<typeof useRemoteResource<T>>;
interface InventoryProps extends ModelsPageProps {
  inventory: Resource<ProviderModelInventory[]>;
  policies: Resource<GatewayModelPolicy[]>;
  preferences: Resource<ConsolePreferences>;
  prices: Resource<ModelPrice[]>;
  onPricesRefresh: (message?: string) => Promise<void>;
}

const MODEL_COLUMNS = [
  { id: "model", label: "模型", align: "left" as const },
  { id: "provider_count", label: "上游 / 可用", align: "left" as const },
  { id: "native_endpoint", label: "原生端点", align: "left" as const },
  { id: "enabled", label: "上游启用", align: "center" as const },
  { id: "price", label: "价格 ($/1M)", align: "right" as const },
  { id: "global", label: "全局", align: "center" as const },
  { id: "actions", label: "", align: "right" as const },
] as const;

function ModelInventory(props: InventoryProps) {
  const { t } = useI18n();
  const { params, filter, update, page, pageSize } = useListQuery();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] =
    useState<ProviderModelInventory | null>(null);
  const [addOpen, setAddOpen] = useState(false);
  const search = params.get("q") ?? "";
  const providerId = params.get("provider_id") ?? "";
  const protocol = ["chat_completions", "responses", "messages", "gemini"].includes(
    params.get("protocol") ?? "",
  )
    ? params.get("protocol")!
    : "";
  const availability = ["available", "unavailable"].includes(
    params.get("availability") ?? "",
  )
    ? params.get("availability")!
    : "";
  const conversion = ["enabled", "disabled", "eligible"].includes(
    params.get("conversion") ?? "",
  )
    ? params.get("conversion")!
    : "";
  const models = props.inventory.data ?? [];
  const priceItems = props.prices.data ?? [];
  const pricesKnown = props.prices.data !== null && !props.prices.error;
  const policiesKnown = props.policies.data !== null && !props.policies.error;
  const filtered = useMemo(
    () =>
      aggregateModels(
        (props.inventory.data ?? []).filter((model) => {
          const query = search.trim().toLowerCase();
          if (
            query &&
            ![
              model.upstream_model,
              model.display?.display_name ?? "",
              ...(model.display?.aliases ?? []),
              model.alias ?? "",
              model.provider_name,
            ].some((value) => value.toLowerCase().includes(query))
          )
            return false;
          if (providerId && String(model.provider_id) !== providerId)
            return false;
          if (
            protocol &&
            !model.native_api_formats.includes(
              protocol as "chat_completions" | "responses" | "messages" | "gemini",
            )
          )
            return false;
          if (
            availability &&
            model.available !== (availability === "available")
          )
            return false;
          if (
            conversion === "eligible" &&
            model.provider_type !== "openai_compatible"
          )
            return false;
          const conversionEnabled =
            model.responses_via_chat_enabled ||
            model.messages_via_chat_enabled;
          if (conversion === "enabled" && !conversionEnabled) return false;
          if (conversion === "disabled" && conversionEnabled) return false;
          return true;
        }),
      ),
    [
      props.inventory.data,
      search,
      providerId,
      protocol,
      availability,
      conversion,
    ],
  );
  const selected = filtered.find((model) => model.name === params.get("model"));
  const disabled = new Set(
    (props.policies.data ?? [])
      .filter((policy) => !policy.enabled)
      .map((policy) => policy.model_name),
  );
  const providerNames = new Map(
    props.providers.map((item) => [
      String(item.provider.id),
      item.provider.name,
    ]),
  );
  for (const model of models)
    providerNames.set(String(model.provider_id), model.provider_name);
  if (providerId && !providerNames.has(providerId))
    providerNames.set(providerId, t("上游 #{{id}}", { id: providerId }));
  const run = async (
    operation: () => Promise<unknown>,
    reload: () => Promise<void>,
    message: string,
  ) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await operation();
      await reload();
      props.onMessage(t(message));
      return true;
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause);
      setError(message);
      props.onMessage(message);
      return false;
    } finally {
      setBusy(false);
    }
  };
  const toggleGlobal = (model: string, enabled: boolean) =>
    void run(
      () =>
        updateGatewayModelPolicy(props.settings, {
          model_name: model,
          enabled,
        }),
      props.policies.reload,
      enabled ? "已取消全局禁用。" : "已全局禁用该模型。",
    );
  const toggleProvider = (model: ProviderModelInventory, enabled: boolean) =>
    void run(
      () => updateProviderModel(props.settings, model.id, { enabled }),
      props.inventory.reload,
      enabled ? "已在此上游启用模型。" : "已在此上游停用模型。",
    );
  const setPrice = (model: ProviderModelInventory, item: ModelPrice | null) =>
    update({
      price_id: item ? String(item.id) : "new",
      price_model: model.upstream_model,
      price_provider: String(model.provider_id),
    });
  return (
    <Box sx={{ display: "grid", gap: 2, minWidth: 0 }}>
      <Stack spacing={2}>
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
              gap: 1,
              flex: 1,
              minWidth: 0,
              "& .MuiInputBase-root": { height: 34, bgcolor: "background.paper" },
            }}
          >
            {
              <>
                <TextField
                  fullWidth={false}
                  value={search}
                  placeholder={t("搜索模型、别名或上游")}
                  onChange={(event) => filter("q", event.target.value, true)}
                  sx={{
                    flex: { sm: "1 1 220px" },
                    maxWidth: { sm: 320 },
                    width: { xs: "100%", sm: "auto" },
                  }}
                  slotProps={{
                    input: {
                      startAdornment: (
                        <InputAdornment position="start">
                          <Search fontSize="small" />
                        </InputAdornment>
                      ),
                    },
                    htmlInput: {
                      ...{ "aria-label": t("搜索模型、别名或上游") },
                    },
                  }}
                />
                <Select
                  displayEmpty
                  value={providerId}
                  inputProps={{ "aria-label": t("上游") }}
                  sx={{ width: { xs: "100%", sm: 164 } }}
                  onChange={(event) =>
                    filter("provider_id", String(event.target.value))
                  }
                >
                  <MenuItem value="">{t("全部上游")}</MenuItem>
                  {Array.from(providerNames, ([id, name]) => (
                    <MenuItem key={id} value={id}>
                      {name}
                    </MenuItem>
                  ))}
                </Select>
                <Select
                  displayEmpty
                  value={protocol}
                  inputProps={{ "aria-label": t("原生端点") }}
                  sx={{ width: { xs: "100%", sm: 172 } }}
                  onChange={(event) =>
                    filter("protocol", String(event.target.value))
                  }
                >
                  <MenuItem value="">{t("全部原生协议")}</MenuItem>
                  <MenuItem value="chat_completions">Chat Completions</MenuItem>
                  <MenuItem value="responses">Responses</MenuItem>
                  <MenuItem value="messages">Messages</MenuItem>
                  <MenuItem value="gemini">Gemini</MenuItem>
                </Select>
                <Select
                  displayEmpty
                  value={availability}
                  inputProps={{ "aria-label": t("库存") }}
                  sx={{ width: { xs: "100%", sm: 156 } }}
                  onChange={(event) =>
                    filter("availability", String(event.target.value))
                  }
                >
                  <MenuItem value="">{t("全部可用状态")}</MenuItem>
                  <MenuItem value="available">{t("可用")}</MenuItem>
                  <MenuItem value="unavailable">{t("同步中已下线")}</MenuItem>
                </Select>
                <Select
                  displayEmpty
                  value={conversion}
                  inputProps={{ "aria-label": t("转协议") }}
                  sx={{ width: { xs: "100%", sm: 164 } }}
                  onChange={(event) =>
                    filter("conversion", String(event.target.value))
                  }
                >
                  <MenuItem value="">{t("全部转换状态")}</MenuItem>
                  <MenuItem value="enabled">{t("已开启转协议")}</MenuItem>
                  <MenuItem value="disabled">{t("未开启转协议")}</MenuItem>
                  <MenuItem value="eligible">{t("可开启转协议")}</MenuItem>
                </Select>
              </>
            }
          </Box>
          <Button
            variant="contained"
            disabled={props.providers.length === 0}
            onClick={() => setAddOpen(true)}
            sx={{ flexShrink: 0 }}
          >
            <AddOutlined fontSize="small" />
            {t("添加模型")}
          </Button>
        </Box>
      </Stack>
      {error ? (
        <Alert severity="error" onClose={() => setError(null)}>
          {error}
        </Alert>
      ) : null}
      {(
        [
          ["库存", props.inventory],
          ["全局", props.policies],
          ["价格", props.prices],
          ["列宽", props.preferences],
        ] as const
      ).map(([label, resource]) =>
        resource.error ? (
          <Alert
            key={label}
            severity="error"
            action={
              <Button onClick={() => void resource.reload()}>
                {t("重试")}
              </Button>
            }
          >
            {t(label)}: {resource.error}
          </Alert>
        ) : null,
      )}
      <Typography variant="caption" color="text.secondary">
        {t("{{count}} 个模型 · 基础价格 / 百万 token", {
          count: filtered.length,
        })}
      </Typography>
      {providerId ? (
        <Typography variant="caption" color="text.secondary">
          {t("启用开关仅影响 {{provider}}，全局状态可在模型详情中管理。", {
            provider: providerNames.get(providerId) ?? providerId,
          })}
        </Typography>
      ) : null}
      {props.inventory.loading && props.inventory.data === null ? (
        <TableSkeleton
          ariaLabel={t("正在读取模型")}
          rows={6}
          minWidth={760}
          containerSx={{ maxHeight: "70dvh" }}
          columns={MODEL_COLUMNS.map((column) => ({
            label: t(column.label),
            align: column.align === "right" ? "right" : undefined,
            skeletonWidth: column.id === "actions" ? 48 : undefined,
          }))}
        />
      ) : null}
      {filtered.length ? (
        <Paper variant="outlined" sx={{ borderRadius: 2, overflow: "hidden" }}>
          <TableContainer
            data-testid="model-inventory-table-container"
            sx={{ maxHeight: "70dvh", borderRadius: 0 }}
          >
            <Table
              stickyHeader
              size="small"
              aria-label={t("模型库存")}
              sx={{
                minWidth: 760,
                "& .MuiTableCell-root": { py: 1.35, px: 2.25 },
              }}
            >
              <TableHead>
                <TableRow>
                  {MODEL_COLUMNS.map((column) => (
                    <TableCell
                      key={column.id}
                      data-column-id={column.id}
                      align={column.align}
                      sx={{ whiteSpace: "nowrap" }}
                    >
                      {t(column.label)}
                    </TableCell>
                  ))}
                </TableRow>
              </TableHead>
              <TableBody>
                {paginate(filtered, page, pageSize).items.map((model) => {
                  const providerModel = providerId
                    ? model.inventories.find(
                        (item) => String(item.provider_id) === providerId,
                      )
                    : null;
                  return (
                    <TableRow key={model.name} hover>
                      <TableCell sx={{ maxWidth: 360 }}>
                        <ModelIdentity
                          id={model.name}
                          display={model.inventories[0]?.display}
                          onOpen={() => update({ model: model.name })}
                        />
                      </TableCell>
                      <TableCell data-column-id="provider_count">
                        <AvailabilitySummary
                          total={model.inventories.length}
                          available={
                            model.inventories.filter((item) => item.available)
                              .length
                          }
                        />
                      </TableCell>
                      <TableCell>
                        <Stack direction="row" sx={{ gap: 0.5, flexWrap: "wrap" }}>
                          {Array.from(
                            new Set(
                              model.inventories.flatMap(
                                (item) => item.native_api_formats,
                              ),
                            ),
                          ).map((format) => (
                            <Chip
                              key={format}
                              variant="filled"
                              label={
                                format === "responses"
                                  ? "Responses"
                                  : format === "messages"
                                    ? "Messages"
                                    : format === "gemini"
                                      ? "Gemini"
                                      : "Chat"
                              }
                              sx={{
                                height: 18,
                                borderRadius: "4px",
                                fontSize: 10.5,
                                fontFamily:
                                  "ui-monospace, SFMono-Regular, Consolas, monospace",
                                bgcolor: "action.selected",
                                color: "text.secondary",
                                "& .MuiChip-label": { px: 0.75 },
                              }}
                            />
                          ))}
                        </Stack>
                      </TableCell>
                      <TableCell align="center">
                        {providerModel ? (
                          <Checkbox
                            size="small"
                            checked={providerModel.enabled}
                            disabled={busy}
                            slotProps={{
                              input: {
                                "aria-label": t(
                                  "切换 {{provider}} 的 {{model}} 启用状态",
                                  {
                                    provider: providerModel.provider_name,
                                    model: providerModel.upstream_model,
                                  },
                                ),
                              },
                            }}
                            onChange={(_, enabled) =>
                              toggleProvider(providerModel, enabled)
                            }
                          />
                        ) : (
                          <Typography
                            component="span"
                            variant="body2"
                            color="text.secondary"
                            sx={{ fontVariantNumeric: "tabular-nums" }}
                          >
                            {
                              model.inventories.filter((item) => item.enabled)
                                .length
                            }{" "}
                            / {model.inventories.length}
                          </Typography>
                        )}
                      </TableCell>
                      <TableCell align="right" sx={{ whiteSpace: "nowrap" }}>
                        <CompactRatePair
                          model={model}
                          prices={pricesKnown ? priceItems : null}
                        />
                      </TableCell>
                      <TableCell align="center">
                        {providerId ? (
                          <Typography
                            variant="body2"
                            color={
                              policiesKnown && disabled.has(model.name)
                                ? "warning.main"
                                : "text.secondary"
                            }
                          >
                            {policiesKnown
                              ? t(
                                  disabled.has(model.name)
                                    ? "已禁用"
                                    : "已启用",
                                )
                              : "—"}
                          </Typography>
                        ) : (
                          <Tooltip title={t("作用于所有上游的同名真实模型。")}>
                            <Box component="span">
                              <Checkbox
                                size="small"
                                checked={
                                  policiesKnown && !disabled.has(model.name)
                                }
                                indeterminate={!policiesKnown}
                                disabled={busy || !policiesKnown}
                                slotProps={{
                                  input: {
                                    "aria-label": t(
                                      "切换 {{model}} 的全局状态",
                                      {
                                        model: model.name,
                                      },
                                    ),
                                  },
                                }}
                                onChange={(_, enabled) =>
                                  toggleGlobal(model.name, enabled)
                                }
                              />
                            </Box>
                          </Tooltip>
                        )}
                      </TableCell>
                      <TableCell align="right">
                        <Button
                          variant="text"
                          size="small"
                          sx={{ minWidth: 0, px: 1, fontSize: 12 }}
                          onClick={() => update({ model: model.name })}
                        >
                          {t("详情")}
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
      ) : !props.inventory.loading && !props.inventory.error ? (
        <Paper
          variant="outlined"
          sx={{ py: 6, px: 2, textAlign: "center", borderRadius: 2 }}
        >
          <Typography variant="subtitle1">{t("未找到模型")}</Typography>
          <Typography color="text.secondary" sx={{ mt: 1 }}>
            {t("尝试放宽筛选条件，或前往上游页同步模型。")}
          </Typography>
          <Box sx={{ mt: 2, display: "flex", justifyContent: "center", gap: 1 }}>
            <Button component={Link} to="/upstreams" variant="outlined">
              {t("前往上游")}
            </Button>
            {props.providers.length > 0 ? (
              <Button variant="contained" onClick={() => setAddOpen(true)}>
                <AddOutlined fontSize="small" />
                {t("添加模型")}
              </Button>
            ) : null}
          </Box>
        </Paper>
      ) : null}
      <Drawer
        anchor="right"
        open={params.has("model") && !params.has("price_id")}
        onClose={() => update({ model: null }, true)}
        slotProps={{
          paper: {
            role: "dialog",
            "aria-modal": true,
            "aria-label": t(selected?.name ?? t("模型详情")),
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
              {t(selected?.name ?? t("模型详情"))}
            </Typography>
            <Typography color="text.secondary" sx={{ mt: 1 }}>
              {t("按上游管理模型与生效价格。")}
            </Typography>
          </Box>
          <IconButton
            aria-label={t("关闭")}
            onClick={() => update({ model: null }, true)}
          >
            <CloseOutlined />
          </IconButton>
        </Box>
        <Box
          sx={{ flex: 1, minHeight: 0, overflowY: "auto", p: { xs: 2, sm: 3 } }}
        >
          {error ? (
            <Alert severity="error" onClose={() => setError(null)}>
              {error}
            </Alert>
          ) : null}
          {props.policies.error ? (
            <Alert
              severity="error"
              action={
                <Button onClick={() => void props.policies.reload()}>
                  {t("重试")}
                </Button>
              }
            >
              {props.policies.error}
            </Alert>
          ) : null}
          {props.inventory.loading && !selected ? (
            <CircularProgress size={24} />
          ) : !selected ? (
            <Alert severity="warning">
              {props.inventory.error ??
                t("当前筛选下未找到该模型，可能已删除。")}
            </Alert>
          ) : (
            <Box sx={{ display: "grid", gap: 2 }}>
              <Box
                sx={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 1.5,
                  flexWrap: "wrap",
                }}
              >
                <ModelIdentity
                  id={selected.name}
                  display={selected.inventories[0]?.display}
                />
                <Button
                  variant="outlined"
                  component={Link}
                  to={`/models/aliases?rule=${encodeURIComponent(selected.name)}&prefill=1`}
                >
                  {t("配置路由规则")}
                </Button>
              </Box>
              <Alert
                severity={
                  policiesKnown && disabled.has(selected.name)
                    ? "warning"
                    : "info"
                }
              >
                <Typography variant="body2">
                  {t(
                    policiesKnown && disabled.has(selected.name)
                      ? "该模型已全局禁用，所有上游均无法使用。"
                      : "作用于所有上游的同名真实模型。",
                  )}
                </Typography>
                <FormControlLabel
                  control={
                    <Checkbox
                      checked={policiesKnown && !disabled.has(selected.name)}
                      indeterminate={!policiesKnown}
                      disabled={busy || !policiesKnown}
                      onChange={(_, enabled) =>
                        toggleGlobal(selected.name, enabled)
                      }
                    />
                  }
                  label={t("全局启用")}
                />
              </Alert>
              {selected.inventories.map((model) => {
                const price = pricesKnown
                  ? effectivePrice(
                      priceItems,
                      model.provider_id,
                      model.upstream_model,
                    )
                  : null;
                const specific =
                  price?.provider_id === model.provider_id ? price : null;
                return (
                  <Card key={model.id} variant="outlined">
                    <CardContent sx={{ display: "grid", gap: 2 }}>
                      <Box
                        sx={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 1,
                        }}
                      >
                        <Typography component="h3" variant="subtitle1">
                          {model.provider_name}
                        </Typography>
                        <Button
                          variant="text"
                          component={Link}
                          to={`/upstreams?provider_id=${model.provider_id}`}
                        >
                          {t("上游详情")}
                        </Button>
                      </Box>
                      <Box sx={{ display: "flex", gap: 1, flexWrap: "wrap" }}>
                        <Chip
                          size="small"
                          label={t(model.available ? "可用" : "已下线")}
                        />
                        {model.native_api_formats.map((format) => (
                          <Chip
                            size="small"
                            variant="outlined"
                            key={format}
                            label={
                              format === "responses"
                                ? "Responses"
                                : format === "messages"
                                  ? "Messages"
                                  : format === "gemini"
                                    ? "Gemini"
                                    : "Chat Completions"
                            }
                          />
                        ))}
                      </Box>
                      {model.alias?.trim() ? (
                        <ModelNameForm
                          key={`${model.id}:${model.alias ?? ""}`}
                          model={model}
                          busy={busy}
                          onSave={(alias) =>
                            void run(
                              () =>
                                updateProviderModel(props.settings, model.id, {
                                  alias,
                                }),
                              props.inventory.reload,
                              "已更新旧版别名。",
                            )
                          }
                        />
                      ) : null}
                      <Box
                        sx={{
                          display: "flex",
                          alignItems: "center",
                          gap: 1,
                          flexWrap: "wrap",
                        }}
                      >
                        <FormControlLabel
                          control={
                            <Checkbox
                              checked={model.enabled}
                              disabled={busy}
                              slotProps={{
                                input: {
                                  "aria-label": t(
                                    "切换 {{provider}} 的 {{model}} 启用状态",
                                    {
                                      provider: model.provider_name,
                                      model: model.upstream_model,
                                    },
                                  ),
                                },
                              }}
                              onChange={(_, enabled) =>
                                toggleProvider(model, enabled)
                              }
                            />
                          }
                          label={t("在此上游启用")}
                        />
                        {model.provider_type === "openai_compatible" ? (
                          <>
                            <FormControlLabel
                              control={
                                <Checkbox
                                  checked={model.responses_via_chat_enabled}
                                  disabled={busy || !model.available}
                                  slotProps={{
                                    input: {
                                      "aria-label": t(
                                        "切换 {{model}} 的 Responses 转协议",
                                        { model: model.upstream_model },
                                      ),
                                    },
                                  }}
                                  onChange={(_, enabled) =>
                                    void run(
                                      () =>
                                        updateProviderModel(
                                          props.settings,
                                          model.id,
                                          {
                                            responses_via_chat_enabled: enabled,
                                          },
                                        ),
                                      props.inventory.reload,
                                      enabled
                                        ? "已开启 Chat → Responses 转协议。"
                                        : "已关闭 Chat → Responses 转协议。",
                                    )
                                  }
                                />
                              }
                              label="Chat → Responses"
                            />
                            <FormControlLabel
                              control={
                                <Checkbox
                                  checked={model.messages_via_chat_enabled}
                                  disabled={busy || !model.available}
                                  slotProps={{
                                    input: {
                                      "aria-label": t(
                                        "切换 {{model}} 的 Messages 转协议",
                                        { model: model.upstream_model },
                                      ),
                                    },
                                  }}
                                  onChange={(_, enabled) =>
                                    void run(
                                      () =>
                                        updateProviderModel(
                                          props.settings,
                                          model.id,
                                          {
                                            messages_via_chat_enabled: enabled,
                                          },
                                        ),
                                      props.inventory.reload,
                                      enabled
                                        ? "已开启 Chat → Messages 转协议。"
                                        : "已关闭 Chat → Messages 转协议。",
                                    )
                                  }
                                />
                              }
                              label="Chat → Messages"
                            />
                          </>
                        ) : model.native_api_formats.includes("responses") ? (
                          <FormControlLabel
                            control={<Checkbox checked disabled />}
                            label={t("原生 Responses")}
                          />
                        ) : null}
                        <Button
                          color="error"
                          disabled={busy}
                          onClick={() => setDeleteTarget(model)}
                        >
                          {t("删除模型")}
                        </Button>
                      </Box>
                      {!pricesKnown ? (
                        <Alert
                          severity="info"
                          action={
                            props.prices.error ? (
                              <Button
                                onClick={() => void props.prices.reload()}
                              >
                                {t("重试")}
                              </Button>
                            ) : undefined
                          }
                        >
                          {t(
                            props.prices.error
                              ? "价格暂不可用，请重试。"
                              : "加载中",
                          )}
                        </Alert>
                      ) : (
                        <>
                          <Typography variant="subtitle2">
                            {t(
                              price
                                ? price.provider_id === null
                                  ? "全局默认"
                                  : "上游专属"
                                : "未定价",
                            )}
                          </Typography>
                          {price ? (
                            <PriceCardDetails card={price.price_data} />
                          ) : null}
                          <Box
                            sx={{ display: "flex", gap: 1, flexWrap: "wrap" }}
                          >
                            <Button
                              variant="outlined"
                              onClick={() => setPrice(model, specific)}
                            >
                              {t(specific ? "编辑专属价格" : "设置专属价格")}
                            </Button>
                            {price?.provider_id === null ? (
                              <Button
                                variant="outlined"
                                onClick={() =>
                                  update({ price_id: String(price.id) })
                                }
                              >
                                {t("编辑全局价格")}
                              </Button>
                            ) : null}
                          </Box>
                        </>
                      )}
                    </CardContent>
                  </Card>
                );
              })}
            </Box>
          )}
        </Box>
      </Drawer>
      <PriceEditorDrawer
        settings={props.settings}
        providers={props.providers}
        items={priceItems}
        loading={props.prices.data === null && props.prices.loading}
        error={props.prices.error}
        onRefresh={props.onPricesRefresh}
        onMessage={props.onMessage}
      />
      <Dialog
        open={!!deleteTarget}
        onClose={busy ? undefined : () => setDeleteTarget(null)}
        aria-label={t("确认删除模型 {{name}}？", {
          name: deleteTarget?.upstream_model ?? "",
        })}
      >
        <DialogTitle>
          {t("确认删除模型 {{name}}？", {
            name: deleteTarget?.upstream_model ?? "",
          })}
        </DialogTitle>
        <DialogContent>
          {error ? <Alert severity="error">{error}</Alert> : null}
          <DialogContentText>{deleteTarget?.provider_name}</DialogContentText>
        </DialogContent>
        <DialogActions>
          <Button
            autoFocus
            variant="outlined"
            disabled={busy}
            onClick={() => setDeleteTarget(null)}
          >
            {t("取消")}
          </Button>
          <Button
            color="error"
            loading={busy}
            onClick={() => {
              if (deleteTarget)
                void run(
                  () => deleteProviderModel(props.settings, deleteTarget.id),
                  props.inventory.reload,
                  "已删除模型。",
                ).then((ok) => {
                  if (ok) setDeleteTarget(null);
                });
            }}
          >
            {t("确认删除")}
          </Button>
        </DialogActions>
      </Dialog>
      <AddProviderModelsDialog
        key={`${addOpen}:${providerId}`}
        open={addOpen}
        settings={props.settings}
        providers={props.providers}
        defaultProviderId={providerId}
        onClose={() => setAddOpen(false)}
        onAdded={async (message) => {
          await Promise.all([props.inventory.reload(), props.prices.reload()]);
          props.onMessage(message);
          setAddOpen(false);
        }}
      />
    </Box>
  );
}

function AddProviderModelsDialog(props: {
  open: boolean;
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  defaultProviderId: string;
  onClose: () => void;
  onAdded: (message: string) => Promise<void>;
}) {
  const { t } = useI18n();
  const formId = useId();
  const [selectedProviderId, setSelectedProviderId] = useState(() => {
    if (
      props.defaultProviderId &&
      props.providers.some(
        (item) => String(item.provider.id) === props.defaultProviderId,
      )
    ) {
      return props.defaultProviderId;
    }
    return props.providers.length === 1
      ? String(props.providers[0].provider.id)
      : "";
  });
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const modelNames = [
    ...new Set(
      draft
        .split(/[\s,，]+/)
        .map((name) => name.trim())
        .filter(Boolean),
    ),
  ];

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) return;
    const providerId = Number(selectedProviderId);
    if (!Number.isSafeInteger(providerId) || providerId <= 0) {
      setError(t("请选择上游。"));
      return;
    }
    if (modelNames.length === 0) {
      setError(t("请至少填写一个模型名称。"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await addProviderModels(props.settings, providerId, modelNames);
      const providerName =
        props.providers.find((item) => item.provider.id === providerId)?.provider
          .name ?? t("上游 #{{id}}", { id: providerId });
      await props.onAdded(
        t("已为 {{provider}} 添加 {{count}} 个模型。", {
          provider: providerName,
          count: modelNames.length,
        }),
      );
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open={props.open}
      onClose={busy ? undefined : props.onClose}
      aria-label={t("手动添加模型")}
    >
      <DialogTitle>{t("手动添加模型")}</DialogTitle>
      <DialogContent>
        <Box
          component="form"
          id={formId}
          onSubmit={(event) => void handleSubmit(event)}
          sx={{ display: "grid", gap: 2, pt: 0.5 }}
        >
          {error ? <Alert severity="error">{error}</Alert> : null}
          <TextField
            select
            required
            label={t("上游")}
            value={selectedProviderId}
            disabled={busy}
            onChange={(event) => setSelectedProviderId(event.target.value)}
          >
            {props.providers.map(({ provider }) => (
              <MenuItem key={provider.id} value={String(provider.id)}>
                {provider.name}
              </MenuItem>
            ))}
          </TextField>
          <TextField
            required
            label={t("模型名称（逗号或空格分隔）")}
            placeholder={t("例如 gpt-6.3-astra")}
            value={draft}
            disabled={busy}
            onChange={(event) => setDraft(event.target.value)}
            helperText={t(
              "用于补充上游未通过同步返回的模型；添加后立即出现在模型列表中，不影响账号模型限制。",
            )}
          />
        </Box>
      </DialogContent>
      <DialogActions>
        <Button variant="outlined" disabled={busy} onClick={props.onClose}>
          {t("取消")}
        </Button>
        <Button
          variant="contained"
          type="submit"
          form={formId}
          loading={busy}
          disabled={busy || !selectedProviderId || modelNames.length === 0}
        >
          {t("添加")}
        </Button>
      </DialogActions>
    </Dialog>
  );
}

function ModelNameForm({
  model,
  busy,
  onSave,
}: {
  model: ProviderModelInventory;
  busy: boolean;
  onSave: (name: string) => void;
}) {
  const { t } = useI18n();
  const fieldId = useId();
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    onSave(String(new FormData(event.currentTarget).get("alias") ?? "").trim());
  };
  return (
    <Box
      component="form"
      onSubmit={save}
      sx={{ display: "flex", alignItems: "flex-end", gap: 1 }}
    >
      <FormControl fullWidth>
        <TextField
          id={fieldId}
          name="alias"
          defaultValue={model.alias ?? ""}
          placeholder={t("留空以清除旧版别名")}
          disabled={busy}
          label={t("旧版单上游别名")}
          helperText={t("建议改用「路由规则」统一管理别名；留空保存即可清除。")}
        />
      </FormControl>
      <Button loading={Boolean(busy)} type="submit" disabled={busy}>
        {t("保存")}
      </Button>
    </Box>
  );
}

function formatCompactRateValue(value: string | null): string {
  if (value === null) return "—";
  if (value === "0" || /^0\.0+$/.test(value)) return "$0";
  return `$${value}`;
}

function CompactRatePair({
  model,
  prices,
}: {
  model: ModelSummary;
  prices: ModelPrice[] | null;
}) {
  const { t } = useI18n();
  if (!prices) {
    return (
      <Typography variant="caption" color="text.secondary">
        —
      </Typography>
    );
  }
  const inputRate = summarizeRate(model.inventories, prices, "input");
  const outputRate = summarizeRate(model.inventories, prices, "output");
  const tiered = model.inventories.some(
    (item) =>
      (effectivePrice(prices, item.provider_id, item.upstream_model)?.price_data
        .tiers.length ?? 0) > 0,
  );
  if (inputRate.missing === "all" && outputRate.missing === "all") {
    return (
      <Typography variant="body2" color="text.secondary" sx={{ fontSize: 12.5 }}>
        {t("未定价")}
      </Typography>
    );
  }
  const formatSide = (rate: ReturnType<typeof summarizeRate>) =>
    rate.missing === "all"
      ? t("未定价")
      : rate.multiple
        ? t("多价格")
        : formatCompactRateValue(rate.value);
  const partial = inputRate.missing === "some" || outputRate.missing === "some";
  return (
    <Box sx={{ fontVariantNumeric: "tabular-nums" }}>
      <Typography
        component="span"
        variant="body2"
        sx={{ fontSize: 12.5, fontWeight: 500 }}
      >
        {formatSide(inputRate)}
      </Typography>
      <Typography
        component="span"
        variant="body2"
        color="text.disabled"
        sx={{ mx: 0.5, fontSize: 12 }}
      >
        /
      </Typography>
      <Typography
        component="span"
        variant="body2"
        sx={{ fontSize: 12.5, fontWeight: 500 }}
      >
        {formatSide(outputRate)}
      </Typography>
      {partial ? (
        <Typography
          variant="caption"
          color="warning.main"
          component="div"
          sx={{ fontSize: 11 }}
        >
          {t("部分未定价")}
        </Typography>
      ) : null}
      {tiered ? (
        <Typography
          variant="caption"
          color="text.secondary"
          component="div"
          sx={{ fontSize: 11 }}
        >
          {t("含阶梯价格")}
        </Typography>
      ) : null}
    </Box>
  );
}

function AvailabilitySummary(props: { total: number; available: number }) {
  const { t } = useI18n();
  const tone =
    props.total === 0 || props.available === 0
      ? "error.main"
      : props.available < props.total
        ? "warning.main"
        : "success.main";
  return (
    <Stack direction="row" sx={{ alignItems: "center", gap: 0.75, fontSize: 12, whiteSpace: "nowrap" }}>
      <Box sx={{ width: 6, height: 6, borderRadius: "50%", bgcolor: tone, flexShrink: 0 }} />
      <Box component="span" sx={{ fontWeight: 600, fontVariantNumeric: "tabular-nums" }}>
        {props.available}/{props.total}
      </Box>
      <Box component="span" sx={{ color: "text.secondary" }}>
        {t("可用")}
      </Box>
    </Stack>
  );
}
