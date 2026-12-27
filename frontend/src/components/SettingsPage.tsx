import DarkModeOutlined from "@mui/icons-material/DarkModeOutlined";
import DownloadOutlined from "@mui/icons-material/DownloadOutlined";
import ExpandMoreOutlined from "@mui/icons-material/ExpandMoreOutlined";
import LightModeOutlined from "@mui/icons-material/LightModeOutlined";
import SettingsBrightnessOutlined from "@mui/icons-material/SettingsBrightnessOutlined";
import SyncOutlined from "@mui/icons-material/SyncOutlined";
import UploadOutlined from "@mui/icons-material/UploadOutlined";
import Dialog from "@mui/material/Dialog";
import DialogActions from "@mui/material/DialogActions";
import DialogContent from "@mui/material/DialogContent";
import DialogContentText from "@mui/material/DialogContentText";
import DialogTitle from "@mui/material/DialogTitle";
import FormControlLabel from "@mui/material/FormControlLabel";
import Stack from "@mui/material/Stack";
import Switch from "@mui/material/Switch";
import { useColorScheme } from "@mui/material/styles";
import { LocaleSwitch } from "@/components/LocaleSwitch";
import Accordion from "@mui/material/Accordion";
import AccordionDetails from "@mui/material/AccordionDetails";
import AccordionSummary from "@mui/material/AccordionSummary";
import Alert from "@mui/material/Alert";
import Chip from "@mui/material/Chip";
import { useEffect, useState, type FormEvent } from "react";

import { useI18n } from "@/lib/i18n";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Card from "@mui/material/Card";
import CardContent from "@mui/material/CardContent";
import Checkbox from "@mui/material/Checkbox";
import FormControl from "@mui/material/FormControl";
import TextField from "@mui/material/TextField";
import Typography from "@mui/material/Typography";
import { Link } from "react-router";
import {
  syncCodexClientVersion,
  updateCodexClientVersion,
  exportConfigBackup,
  restoreConfigBackup,
  updateRuntimeSetting,
} from "../lib/api";
import {
  formatBytes,
  formatCommitShort,
  formatDateTime,
  formatMs,
  formatVersionLabel,
} from "../lib/format";
import type {
  CodexClientVersionStatus,
  ConnectionSettings,
  RuntimeEnvPreviewResponse,
  RuntimeSettingView,
  RuntimeSettingsResponse,
  ConfigBackupDocument,
  ConfigRestoreSummary,
  SystemConfigResponse,
} from "../lib/types";
interface SettingsPageProps {
  settings: ConnectionSettings;
  systemConfig: SystemConfigResponse | null;
  runtimeSettings: RuntimeSettingsResponse | null;
  runtimeEnvPreview: RuntimeEnvPreviewResponse | null;
  onApiBaseChange: (value: string) => void;
  onAdminTokenChange: (value: string) => void;
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
}
type SectionKey =
  | "basic"
  | "runtime"
  | "routing"
  | "stability"
  | "retention"
  | "pricing"
  | "beta";
function readString(formData: FormData, key: string) {
  return String(formData.get(key) ?? "").trim();
}
function parseCodexClientVersionStatus(
  value: RuntimeSettingView["value"] | undefined,
): CodexClientVersionStatus | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  if (
    typeof record.effective_version !== "string" ||
    typeof record.builtin_version !== "string" ||
    typeof record.auto_sync !== "boolean"
  ) {
    return null;
  }
  return {
    effective_version: record.effective_version,
    source: typeof record.source === "string" ? record.source : "builtin",
    builtin_version: record.builtin_version,
    auto_sync: record.auto_sync,
    manual_version:
      typeof record.manual_version === "string" ? record.manual_version : null,
    synced_version:
      typeof record.synced_version === "string" ? record.synced_version : null,
    synced_at_ms:
      typeof record.synced_at_ms === "number" ? record.synced_at_ms : null,
    last_attempt_at_ms:
      typeof record.last_attempt_at_ms === "number"
        ? record.last_attempt_at_ms
        : null,
    last_error:
      typeof record.last_error === "string" ? record.last_error : null,
    sync_interval_secs:
      typeof record.sync_interval_secs === "number"
        ? record.sync_interval_secs
        : 21600,
  };
}
export function SettingsPage(props: SettingsPageProps) {
  const { t } = useI18n();
  const [openSection, setOpenSection] = useState<SectionKey | null>("basic");
  const { mode, setMode } = useColorScheme();
  const currentMode = mode ?? "system";
  const [busy, setBusy] = useState(false);
  const [saveError, setSaveError] = useState<{
    key: string;
    message: string;
  } | null>(null);
  const codexVersionStatus = parseCodexClientVersionStatus(
    props.runtimeSettings?.settings.find(
      (setting) => setting.key === "codex_client_version",
    )?.value,
  );
  const toggleSection = (key: SectionKey) =>
    setOpenSection((current) => (current === key ? null : key));
  const submitRuntimeSetting = async (
    event: FormEvent<HTMLFormElement>,
    setting: RuntimeSettingView,
  ) => {
    event.preventDefault();
    if (busy) return;
    setSaveError(null);
    if (!props.settings.adminToken.trim()) {
      props.onMessage("请先填写管理员口令。");
      return;
    }
    if (!setting.editable) {
      props.onMessage("该设置需要重启后调整。");
      return;
    }
    const formData = new FormData(event.currentTarget);
    const raw = readString(formData, `runtime_${setting.key}`);
    let value: string | number | boolean | null = raw;
    if (typeof setting.value === "boolean") {
      value = formData.get(`runtime_${setting.key}`) === "on";
    } else if (typeof setting.value === "number") {
      const parsed = Number(raw);
      if (!Number.isFinite(parsed)) {
        props.onMessage("请输入有效数字。");
        return;
      }
      value = parsed;
    }
    setBusy(true);
    try {
      await updateRuntimeSetting(props.settings, setting.key, value);
      await props.onRefresh(`${setting.label} 已更新。`);
    } catch (error) {
      props.onMessage(
        error instanceof Error ? error.message : "更新设置失败。",
      );
    } finally {
      setBusy(false);
    }
  };
  const renderRuntimeSetting = (setting: RuntimeSettingView) => (
    <Box
      key={`${setting.key}:${String(setting.value)}`}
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
      onSubmit={(event) => void submitRuntimeSetting(event, setting)}
      component="form"
    >
      <Box
        sx={{
          marginBottom: "0.75rem",
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: "0.625rem",
        }}
      >
        <Box>
          <Box
            sx={{
              fontSize: "0.875rem",
              fontWeight: "500",
              color: "var(--mui-palette-text-primary)",
            }}
          >
            {t(setting.label)}
          </Box>
          <Box
            sx={{
              marginTop: "0.125rem",
              fontSize: "0.75rem",
              textTransform: "uppercase",
              letterSpacing: "0.1em",
              color: "var(--mui-palette-text-secondary)",
            }}
          >
            {setting.requires_restart ? "重启生效" : "立即生效"}
          </Box>
        </Box>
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
            )[setting.editable ? "normal" : "warning"]
          }
          label={t(setting.editable ? "可修改" : "需重启")}
        />
      </Box>

      <RuntimeSettingControl setting={setting} />
      {saveError?.key === setting.key ? (
        <Alert severity="error" sx={{ mt: 1 }}>
          {saveError.message}
        </Alert>
      ) : null}
      {setting.key === "outbound_proxy_url" ? (
        <Typography variant="body2" color="text.secondary" sx={{ mt: 1 }}>
          {t(
            "支持 http://、https://、socks5://、socks5h://（可带用户名密码，保存后自动加密并脱敏展示）；留空表示直连，单渠道可在渠道高级设置中覆盖或填 direct 跳过全局代理。",
          )}
        </Typography>
      ) : null}
      {setting.key === "encrypted_content_recovery" ? (
        <Box
          sx={{
            marginTop: "0.5rem",
            ":where(& > :not(:last-child))": {
              marginBlockStart: "calc(0.5rem * 0)",
              marginBlockEnd: "calc(0.5rem * calc(1 - 0))",
            },
          }}
        >
          <Typography variant="body2" color="text.secondary">
            {t(
              "遇到加密内容校验失败时，清理加密推理内容并在当前账号重试一次；同一会话后续请求自动过滤已失效的旧密文。",
            )}
          </Typography>
          <Typography variant="body2" color="warning.main">
            {t(
              "实验功能，默认关闭。恢复会移除加密压缩项，可能丢失早期上下文；保留可见消息和工具记录。",
            )}
          </Typography>
        </Box>
      ) : null}

      <Box
        sx={{
          marginTop: "0.75rem",
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: "0.625rem",
          borderTopStyle: "solid",
          borderTopWidth: "1px",
          borderColor:
            "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
          paddingTop: "0.75rem",
        }}
      >
        <Box
          sx={{
            fontSize: "0.75rem",
            textTransform: "uppercase",
            letterSpacing: "0.1em",
            color: "var(--mui-palette-text-secondary)",
          }}
          component="span"
        >
          {t("默认")} {formatSettingValue(setting.default_value)}
        </Box>
        <Button
          type="submit"
          size="small"
          disabled={!setting.editable}
          loading={busy}
        >
          {t("保存")}
        </Button>
      </Box>
    </Box>
  );
  return (
    <Box sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
      <Card>
        <Box
          sx={{
            display: "flex",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 2,
            px: 2.25,
            py: 1.75,
          }}
        >
          <Typography component="div" sx={{ fontSize: 14, fontWeight: 600 }}>
            {t("界面偏好")}
          </Typography>
          <Stack
            direction="row"
            sx={{ alignItems: "center", flexWrap: "wrap", gap: 2 }}
          >
            <Stack direction="row" sx={{ alignItems: "center", gap: 1 }}>
              <Typography variant="caption" color="text.secondary">
                {t("外观")}
              </Typography>
              <Box
                role="group"
                aria-label={t("外观")}
                sx={{
                  display: "inline-flex",
                  alignItems: "center",
                  gap: "2px",
                  p: "2px",
                  borderRadius: 1.5,
                  border: "1px solid",
                  borderColor: "divider",
                  bgcolor: "background.paper",
                }}
              >
                {(
                  [
                    ["system", "跟随系统", SettingsBrightnessOutlined],
                    ["light", "浅色", LightModeOutlined],
                    ["dark", "深色", DarkModeOutlined],
                  ] as const
                ).map(([value, label, Icon]) => {
                  const active = currentMode === value;
                  return (
                    <Button
                      key={value}
                      type="button"
                      size="small"
                      variant="text"
                      aria-pressed={active}
                      onClick={() => setMode(value)}
                      sx={{
                        minHeight: 24,
                        height: 24,
                        minWidth: 0,
                        px: 1.1,
                        py: 0,
                        fontSize: 12,
                        fontWeight: active ? 600 : 400,
                        borderRadius: 1,
                        bgcolor: active ? "action.selected" : "transparent",
                        color: active ? "primary.main" : "text.secondary",
                        boxShadow: "none",
                        "& .MuiSvgIcon-root": { fontSize: 15 },
                        "&:hover": {
                          bgcolor: active ? "action.selected" : "action.hover",
                          color: active ? "primary.main" : "text.primary",
                        },
                      }}
                    >
                      <Icon fontSize="small" />
                      {t(label)}
                    </Button>
                  );
                })}
              </Box>
            </Stack>
            <Stack direction="row" sx={{ alignItems: "center", gap: 1 }}>
              <Typography variant="caption" color="text.secondary">
                {t("语言")}
              </Typography>
              <LocaleSwitch />
            </Stack>
          </Stack>
        </Box>
      </Card>
      <Card>
        <Box
          sx={{
            display: "flex",
            flexDirection: "column",
            gap: "0.5rem",
            padding: "1rem",
            paddingBottom: "0.75rem",
          }}
        >
          <Box
            sx={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: "0.625rem",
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
                {t("基础连接")}
              </Typography>
            </Box>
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
                )[props.settings.adminToken.trim() ? "normal" : "warning"]
              }
              label={t(props.settings.adminToken.trim() ? "已连接" : "未连接")}
            />
          </Box>
        </Box>
        <CardContent>
          <Box
            sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}
            onSubmit={(event) => {
              event.preventDefault();
              void props.onRefresh("连接信息已刷新。");
            }}
            component="form"
          >
            <Box
              sx={{
                display: "grid",
                gap: "1rem",
                "@media (width >= 48rem)": {
                  gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                },
              }}
            >
              <FormControl>
                <TextField
                  label={t("服务地址")}
                  id="settings-api-base"
                  value={props.settings.apiBase}
                  onChange={(event) =>
                    props.onApiBaseChange(event.target.value)
                  }
                />
              </FormControl>
              <FormControl>
                <TextField
                  label={t("管理员口令")}
                  id="settings-admin-token"
                  type="password"
                  value={props.settings.adminToken}
                  onChange={(event) =>
                    props.onAdminTokenChange(event.target.value)
                  }
                />
              </FormControl>
            </Box>
            <Box
              sx={{
                display: "flex",
                justifyContent: "flex-end",
                borderTopStyle: "solid",
                borderTopWidth: "1px",
                borderColor:
                  "color-mix(in oklab, var(--mui-palette-divider) 40%, transparent)",
                paddingTop: "0.75rem",
              }}
            >
              <Button type="submit">{t("刷新连接")}</Button>
            </Box>
          </Box>
        </CardContent>
      </Card>

      {codexVersionStatus ? (
        <CodexClientVersionCard
          settings={props.settings}
          status={codexVersionStatus}
          onRefresh={props.onRefresh}
          onMessage={props.onMessage}
        />
      ) : null}

      <Accordion
        expanded={openSection === "basic"}
        onChange={() => toggleSection("basic")}
        disableGutters
      >
        <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
          <Box>
            <Typography component="h2" variant="h2">
              {t("基础设置")}
            </Typography>
          </Box>
        </AccordionSummary>
        <AccordionDetails>
          {
            <>
              <Box
                sx={{
                  display: "grid",
                  gap: "1rem",
                  "@media (width >= 48rem)": {
                    gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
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
                    {t("服务版本")}
                  </Box>
                  <Box
                    sx={{
                      marginTop: "0.375rem",
                      wordBreak: "break-all",
                      fontSize: "0.875rem",
                      color: "var(--mui-palette-text-primary)",
                    }}
                  >
                    {t(formatVersionLabel(props.systemConfig?.build?.version))}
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
                    {t("构建提交")}
                  </Box>
                  <Box
                    sx={{
                      marginTop: "0.375rem",
                      wordBreak: "break-all",
                      fontSize: "0.875rem",
                      color: "var(--mui-palette-text-primary)",
                    }}
                  >
                    {t(formatCommitShort(props.systemConfig?.build?.commit))}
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
                    {t("请求大小限制")}
                  </Box>
                  <Box
                    sx={{
                      marginTop: "0.375rem",
                      wordBreak: "break-all",
                      fontSize: "0.875rem",
                      color: "var(--mui-palette-text-primary)",
                    }}
                  >
                    {t(
                      props.systemConfig
                        ? formatBytes(
                            props.systemConfig.basic.max_request_bytes,
                          )
                        : "—",
                    )}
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
                    {t("统计刷新")}
                  </Box>
                  <Box
                    sx={{
                      marginTop: "0.375rem",
                      wordBreak: "break-all",
                      fontSize: "0.875rem",
                      color: "var(--mui-palette-text-primary)",
                    }}
                  >
                    {t(
                      props.systemConfig
                        ? `${props.systemConfig.basic.stats_flush_interval_ms}ms`
                        : "—",
                    )}
                  </Box>
                </Box>
              </Box>
            </>
          }
        </AccordionDetails>
      </Accordion>

      <ConfigBackupCard
        settings={props.settings}
        onRefresh={props.onRefresh}
        onMessage={props.onMessage}
      />

      <Accordion disableGutters>
        <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
          {" "}
          {t("高级设置")}
        </AccordionSummary>
        <AccordionDetails>
          <Box sx={{ display: "flex", flexDirection: "column", gap: "1rem" }}>
            <Accordion
              expanded={openSection === "beta"}
              onChange={() => toggleSection("beta")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("Beta 功能")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Box
                      sx={{
                        display: "grid",
                        gap: "0.75rem",
                        "@media (width >= 48rem)": {
                          gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                        },
                      }}
                    >
                      {(props.runtimeSettings?.settings ?? [])
                        .filter((setting) => setting.group === "beta")
                        .map(renderRuntimeSetting)}
                    </Box>
                  </>
                }
              </AccordionDetails>
            </Accordion>
            <Accordion
              expanded={openSection === "runtime"}
              onChange={() => toggleSection("runtime")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("运行设置")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Box sx={{ display: "grid", gap: "1rem" }}>
                      <Box
                        sx={{
                          display: "grid",
                          gap: "0.75rem",
                          "@media (width >= 48rem)": {
                            gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
                          },
                        }}
                      >
                        {(props.runtimeSettings?.settings ?? [])
                          .filter(
                            (setting) =>
                              setting.group !== "beta" &&
                              setting.key !== "price_sync" &&
                              setting.key !== "codex_client_version" &&
                              setting.key !== "endpoint_selector_strategy",
                          )
                          .map(renderRuntimeSetting)}
                      </Box>

                      {props.runtimeEnvPreview
                        ? ((preview) => (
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
                                  marginBottom: "0.75rem",
                                  display: "flex",
                                  alignItems: "center",
                                  justifyContent: "space-between",
                                  gap: "0.625rem",
                                }}
                              >
                                <Box>
                                  <Box
                                    sx={{
                                      fontSize: "0.875rem",
                                      fontWeight: "500",
                                      color: "var(--mui-palette-text-primary)",
                                    }}
                                    component="h3"
                                  >
                                    {t("低内存建议")}
                                  </Box>
                                  <Box
                                    sx={{
                                      marginTop: "0.125rem",
                                      fontSize: "0.75rem",
                                      color:
                                        "var(--mui-palette-text-secondary)",
                                    }}
                                    component="p"
                                  >
                                    {t("适合少量用户和低请求量部署。")}
                                  </Box>
                                </Box>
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
                                    )["normal"]
                                  }
                                  label={t("建议值")}
                                />
                              </Box>
                              <Box
                                sx={{
                                  display: "grid",
                                  gap: "0.625rem",
                                  "@media (width >= 48rem)": {
                                    gridTemplateColumns:
                                      "repeat(2, minmax(0, 1fr))",
                                  },
                                }}
                              >
                                {preview.restart_settings.map((item) => (
                                  <Box
                                    key={item.key}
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
                                        color:
                                          "var(--mui-palette-text-secondary)",
                                      }}
                                    >
                                      {t(item.label)}
                                    </Box>
                                    <Box
                                      sx={{
                                        marginTop: "0.375rem",
                                        wordBreak: "break-all",
                                        fontSize: "0.875rem",
                                        color:
                                          "var(--mui-palette-text-primary)",
                                      }}
                                    >
                                      {t(
                                        `${formatSettingValue(item.current)} → ${formatSettingValue(item.recommended)}`,
                                      )}
                                    </Box>
                                  </Box>
                                ))}
                              </Box>
                            </Box>
                          ))(props.runtimeEnvPreview)
                        : null}
                    </Box>
                  </>
                }
              </AccordionDetails>
            </Accordion>

            <Accordion
              expanded={openSection === "routing"}
              onChange={() => toggleSection("routing")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("分配设置")}
                  </Typography>
                  <Typography color="text.secondary">
                    {t("查看请求分配策略。")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Box
                      sx={{
                        display: "grid",
                        gap: "1rem",
                        "@media (width >= 48rem)": {
                          gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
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
                          {t("地址选择")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t("健康地址按顺序选择")}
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
                          {t("返回用量")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig?.routing.inject_include_usage
                              ? "开启"
                              : "已关闭",
                          )}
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
                          {t("上游刷新")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? formatMs(
                                  props.systemConfig.routing
                                    .upstream_cache_ttl_ms,
                                )
                              : "—",
                          )}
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
                          {t("密钥刷新")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? formatMs(
                                  props.systemConfig.routing
                                    .api_key_cache_ttl_ms,
                                )
                              : "—",
                          )}
                        </Box>
                      </Box>
                    </Box>
                  </>
                }
              </AccordionDetails>
            </Accordion>

            <Accordion
              expanded={openSection === "stability"}
              onChange={() => toggleSection("stability")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("稳定性与保护")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Box
                      sx={{
                        display: "grid",
                        gap: "1rem",
                        "@media (width >= 48rem)": {
                          gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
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
                          {t("单次请求最多尝试")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t("3 次")}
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
                          {t("首次故障冷却")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t("至少 30 秒，反复失败递增")}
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
                          {t("失败阈值")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            String(
                              props.systemConfig?.stability
                                .circuit_breaker_failure_threshold ?? "—",
                            ),
                          )}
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
                          {t("熔断时长")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? formatMs(
                                  props.systemConfig.stability
                                    .circuit_breaker_open_ms,
                                )
                              : "—",
                          )}
                        </Box>
                      </Box>
                    </Box>
                  </>
                }
              </AccordionDetails>
            </Accordion>

            <Accordion
              expanded={openSection === "retention"}
              onChange={() => toggleSection("retention")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("数据保留与归档")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Box
                      sx={{
                        display: "grid",
                        gap: "1rem",
                        "@media (width >= 48rem)": {
                          gridTemplateColumns: "repeat(2, minmax(0, 1fr))",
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
                          {t("请求日志保留")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? `${props.systemConfig.retention.request_log_retention_days} 天`
                              : "—",
                          )}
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
                          {t("统计保留")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? `${props.systemConfig.retention.stats_daily_retention_days} 天`
                              : "—",
                          )}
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
                          {t("清理间隔")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? formatMs(
                                  props.systemConfig.retention
                                    .cleanup_interval_ms,
                                )
                              : "—",
                          )}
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
                          {t("删除批次")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig
                              ? String(
                                  props.systemConfig.retention.delete_batch,
                                )
                              : "—",
                          )}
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
                          {t("归档")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(
                            props.systemConfig?.retention.archive_enabled
                              ? "开启"
                              : "已关闭",
                          )}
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
                          {t("归档目录")}
                        </Box>
                        <Box
                          sx={{
                            marginTop: "0.375rem",
                            wordBreak: "break-all",
                            fontSize: "0.875rem",
                            color: "var(--mui-palette-text-primary)",
                          }}
                        >
                          {t(props.systemConfig?.retention.archive_dir ?? "—")}
                        </Box>
                      </Box>
                    </Box>
                  </>
                }
              </AccordionDetails>
            </Accordion>

            <Accordion
              expanded={openSection === "pricing"}
              onChange={() => toggleSection("pricing")}
              disableGutters
            >
              <AccordionSummary expandIcon={<ExpandMoreOutlined />}>
                <Box>
                  <Typography component="h2" variant="h2">
                    {t("价格与成本")}
                  </Typography>
                </Box>
              </AccordionSummary>
              <AccordionDetails>
                {
                  <>
                    <Button
                      component={Link}
                      to="/models/prices"
                      variant="outlined"
                    >
                      {t("前往价格管理")}
                    </Button>
                  </>
                }
              </AccordionDetails>
            </Accordion>
          </Box>
        </AccordionDetails>
      </Accordion>
    </Box>
  );
}

function CodexClientVersionCard(props: {
  settings: ConnectionSettings;
  status: CodexClientVersionStatus;
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
}) {
  const { t } = useI18n();
  const [autoSync, setAutoSync] = useState(props.status.auto_sync);
  const [manualVersion, setManualVersion] = useState(
    props.status.manual_version ?? "",
  );
  const [saving, setSaving] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  useEffect(() => {
    setAutoSync(props.status.auto_sync);
    setManualVersion(props.status.manual_version ?? "");
  }, [props.status.auto_sync, props.status.manual_version]);

  const sourceLabel =
    props.status.source === "manual"
      ? t("手动指定")
      : props.status.source === "synced"
        ? t("自动同步")
        : t("内置默认");

  const handleSave = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving || syncing) return;
    setActionError(null);
    if (!props.settings.adminToken.trim()) {
      props.onMessage(t("请先填写管理员口令。"));
      return;
    }
    setSaving(true);
    try {
      const trimmed = manualVersion.trim();
      const updated = await updateCodexClientVersion(props.settings, {
        auto_sync: autoSync,
        manual_version: trimmed ? trimmed : null,
      });
      await props.onRefresh(
        t("Codex 客户端版本已更新（当前生效 {{version}}）。", {
          version: updated.effective_version,
        }),
      );
    } catch (error) {
      const message =
        error instanceof Error ? error.message : t("更新 Codex 客户端版本失败。");
      setActionError(message);
      props.onMessage(message);
    } finally {
      setSaving(false);
    }
  };

  const handleSync = async () => {
    if (saving || syncing) return;
    setActionError(null);
    if (!props.settings.adminToken.trim()) {
      props.onMessage(t("请先填写管理员口令。"));
      return;
    }
    setSyncing(true);
    try {
      const updated = await syncCodexClientVersion(props.settings);
      await props.onRefresh(
        t("已同步 Codex 客户端版本：{{version}}。", {
          version: updated.synced_version ?? updated.effective_version,
        }),
      );
    } catch (error) {
      const message =
        error instanceof Error ? error.message : t("同步 Codex 客户端版本失败。");
      setActionError(message);
      props.onMessage(message);
      await props.onRefresh();
    } finally {
      setSyncing(false);
    }
  };

  return (
    <Card>
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 1.5,
          px: 2,
          pt: 2,
          pb: 1,
        }}
      >
        <Typography component="div" sx={{ fontSize: 14, fontWeight: 600 }}>
          {t("Codex 客户端版本")}
        </Typography>
        <Chip
          size="small"
          color={props.status.source === "builtin" ? "default" : "success"}
          label={t("生效 {{version}} · {{source}}", {
            version: props.status.effective_version,
            source: sourceLabel,
          })}
        />
      </Box>
      <CardContent sx={{ pt: 0.5 }}>
        <Box
          component="form"
          onSubmit={(event) => void handleSave(event)}
          sx={{ display: "flex", flexDirection: "column", gap: 1.5 }}
        >
          <Typography variant="body2" color="text.secondary">
            {t(
              "用于拉取 Codex OAuth 模型列表与兜底客户端请求头；低于此版本的官方客户端也会自动抬升。",
            )}
          </Typography>
          <Stack
            direction="row"
            useFlexGap
            spacing={2}
            sx={{ flexWrap: "wrap", color: "text.secondary" }}
          >
            <Typography variant="caption" color="text.secondary">
              {t("已同步版本")}：{props.status.synced_version ?? "—"}
            </Typography>
            <Typography variant="caption" color="text.secondary">
              {t("内置保底")}：{props.status.builtin_version}
            </Typography>
            <Typography variant="caption" color="text.secondary">
              {t("上次同步")}：
              {props.status.synced_at_ms
                ? formatDateTime(props.status.synced_at_ms)
                : t("尚未同步")}
            </Typography>
          </Stack>
          {actionError ? <Alert severity="error">{actionError}</Alert> : null}
          {!actionError && props.status.last_error ? (
            <Alert severity="warning">
              {t("最近同步失败：{{error}}", { error: props.status.last_error })}
            </Alert>
          ) : null}
          <FormControlLabel
            control={
              <Switch
                checked={autoSync}
                onChange={(_, checked) => setAutoSync(checked)}
                disabled={saving || syncing}
              />
            }
            label={t("每 6 小时自动同步 openai/codex 最新稳定版")}
          />
          <TextField
            size="small"
            fullWidth
            label={t("手动指定版本（留空则自动跟随）")}
            placeholder={t("例如 0.177.3")}
            value={manualVersion}
            onChange={(event) => setManualVersion(event.target.value)}
            disabled={saving || syncing}
          />
          <Box
            sx={{
              display: "flex",
              justifyContent: "flex-end",
              flexWrap: "wrap",
              gap: 1,
              borderTop: 1,
              borderColor: "divider",
              pt: 1.5,
            }}
          >
            <Button
              type="button"
              variant="outlined"
              size="small"
              startIcon={<SyncOutlined fontSize="small" />}
              disabled={saving}
              loading={syncing}
              onClick={() => void handleSync()}
            >
              {t("立即同步")}
            </Button>
            <Button
              type="submit"
              size="small"
              disabled={syncing}
              loading={saving}
            >
              {t("保存")}
            </Button>
          </Box>
        </Box>
      </CardContent>
    </Card>
  );
}

function RuntimeSettingControl(props: { setting: RuntimeSettingView }) {
  const { t } = useI18n();
  const setting = props.setting;
  if (typeof setting.value === "boolean") {
    return (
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
          name={`runtime_${setting.key}`}
          defaultChecked={setting.value}
          disabled={!setting.editable}
        />
        <Box component="span">
          {t(
            setting.key === "encrypted_content_recovery"
              ? "启用加密内容恢复"
              : setting.value
                ? "开启"
                : "关闭",
          )}
        </Box>
      </Box>
    );
  }
  if (typeof setting.value === "number") {
    return (
      <TextField
        name={`runtime_${setting.key}`}
        type="number"
        defaultValue={String(setting.value)}
        disabled={!setting.editable}
      />
    );
  }
  return (
    <TextField
      name={`runtime_${setting.key}`}
      defaultValue={String(setting.value ?? "")}
      fullWidth
      placeholder={
        setting.key === "outbound_proxy_url"
          ? t("例如 http://127.0.0.1:7890 或 socks5h://user:pass@127.0.0.1:1080")
          : undefined
      }
      disabled={!setting.editable}
    />
  );
}
function ConfigBackupCard(props: {
  settings: ConnectionSettings;
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
}) {
  const { t } = useI18n();
  const [includeSecrets, setIncludeSecrets] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [rawJson, setRawJson] = useState("");
  const [fileName, setFileName] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [applying, setApplying] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [previewSummary, setPreviewSummary] =
    useState<ConfigRestoreSummary | null>(null);

  const ensureToken = () => {
    if (!props.settings.adminToken.trim()) {
      props.onMessage(t("请先填写管理员口令。"));
      return false;
    }
    return true;
  };

  const parseBackupDocument = (): ConfigBackupDocument | null => {
    const trimmed = rawJson.trim();
    if (!trimmed) {
      setErrorMessage(t("请先选择或粘贴配置备份 JSON。"));
      return null;
    }
    try {
      const parsed = JSON.parse(trimmed) as ConfigBackupDocument;
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        setErrorMessage(t("备份内容必须是 JSON 对象。"));
        return null;
      }
      return parsed;
    } catch (error) {
      setErrorMessage(
        error instanceof Error
          ? t("JSON 解析失败：{{message}}", { message: error.message })
          : t("JSON 解析失败。"),
      );
      return null;
    }
  };

  const handleExport = async () => {
    if (exporting || !ensureToken()) return;
    setErrorMessage(null);
    setExporting(true);
    try {
      const doc = await exportConfigBackup(props.settings, includeSecrets);
      const text = `${JSON.stringify(doc, null, 2)}\n`;
      const blob = new Blob([text], { type: "application/json;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
      const link = document.createElement("a");
      link.href = url;
      link.download = includeSecrets
        ? `faro-config-backup-secrets-${stamp}.json`
        : `faro-config-backup-${stamp}.json`;
      document.body.appendChild(link);
      link.click();
      link.remove();
      URL.revokeObjectURL(url);
      props.onMessage(
        t(
          includeSecrets
            ? "已导出完整配置备份（含明文密钥与代理密码，请妥善保管）。"
            : "已导出脱敏配置备份 JSON。",
        ),
      );
    } catch (error) {
      const message =
        error instanceof Error ? error.message : t("导出配置备份失败。");
      setErrorMessage(message);
    } finally {
      setExporting(false);
    }
  };

  const handleFileChange = async (file: File | null) => {
    if (!file) return;
    setErrorMessage(null);
    setPreviewSummary(null);
    try {
      const content = await file.text();
      setRawJson(content);
      setFileName(file.name);
    } catch (error) {
      setErrorMessage(
        error instanceof Error ? error.message : t("读取备份文件失败。"),
      );
    }
  };

  const handlePreview = async () => {
    if (previewing || applying || !ensureToken()) return;
    setErrorMessage(null);
    const parsed = parseBackupDocument();
    if (!parsed) return;
    setPreviewing(true);
    try {
      const summary = await restoreConfigBackup(props.settings, parsed, true);
      setPreviewSummary(summary);
    } catch (error) {
      setPreviewSummary(null);
      setErrorMessage(
        error instanceof Error ? error.message : t("校验配置备份失败。"),
      );
    } finally {
      setPreviewing(false);
    }
  };

  const handleApply = async () => {
    if (applying || !ensureToken()) return;
    setErrorMessage(null);
    const parsed = parseBackupDocument();
    if (!parsed) return;
    setApplying(true);
    try {
      const summary = await restoreConfigBackup(props.settings, parsed, false);
      setPreviewSummary(summary);
      setConfirmOpen(false);
      await props.onRefresh(
        t(
          "配置恢复完成：新增渠道 {{created}}、更新渠道 {{updated}}、路由 {{routes}}、价格 {{prices}}。",
          {
            created: summary.upstreams_created,
            updated: summary.upstreams_updated,
            routes: summary.routes_saved,
            prices: summary.prices_upserted,
          },
        ),
      );
    } catch (error) {
      setErrorMessage(
        error instanceof Error ? error.message : t("恢复配置失败。"),
      );
    } finally {
      setApplying(false);
    }
  };

  return (
    <Card>
      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 1.5,
          px: 2.25,
          pt: 2,
          pb: 1,
        }}
      >
        <Box>
          <Typography component="div" sx={{ fontSize: 14, fontWeight: 600 }}>
            {t("配置备份与恢复")}
          </Typography>
          <Typography variant="caption" color="text.secondary">
            {t(
              "可视化导出或恢复运行时设置、上游渠道、模型路由策略与模型价格，无需手动编辑配置文件。",
            )}
          </Typography>
        </Box>
      </Box>
      <CardContent sx={{ display: "flex", flexDirection: "column", gap: 2 }}>
        <Stack
          direction={{ xs: "column", sm: "row" }}
          spacing={1.5}
          sx={{
            alignItems: { xs: "flex-start", sm: "center" },
            justifyContent: "space-between",
            p: 1.5,
            borderRadius: 2,
            border: 1,
            borderColor: "divider",
          }}
        >
          <FormControlLabel
            control={
              <Switch
                checked={includeSecrets}
                onChange={(_, checked) => setIncludeSecrets(checked)}
                disabled={exporting}
              />
            }
            label={t("导出包含明文上游密钥与代理密码（默认脱敏）")}
          />
          <Button
            type="button"
            variant="outlined"
            size="small"
            startIcon={<DownloadOutlined fontSize="small" />}
            loading={exporting}
            onClick={() => void handleExport()}
          >
            {t("导出配置 JSON")}
          </Button>
        </Stack>

        <Box sx={{ display: "flex", flexDirection: "column", gap: 1.25 }}>
          <Stack
            direction="row"
            spacing={1}
            useFlexGap
            sx={{ alignItems: "center", flexWrap: "wrap" }}
          >
            <Button
              component="label"
              variant="outlined"
              size="small"
              startIcon={<UploadOutlined fontSize="small" />}
              disabled={previewing || applying}
            >
              {t("选择备份 JSON 文件")}
              <Box
                component="input"
                type="file"
                accept="application/json,.json"
                sx={{ display: "none" }}
                onChange={(event) => {
                  const input = event.currentTarget as HTMLInputElement;
                  const file = input.files?.[0] ?? null;
                  void handleFileChange(file);
                  input.value = "";
                }}
              />
            </Button>
            {fileName ? (
              <Chip size="small" variant="outlined" label={fileName} />
            ) : null}
          </Stack>
          <TextField
            multiline
            minRows={4}
            maxRows={10}
            fullWidth
            size="small"
            label={t("配置备份 JSON 内容")}
            placeholder={t('选择上方文件，或直接粘贴 {"schema_version": 1, ...}')}
            value={rawJson}
            onChange={(event) => {
              setRawJson(event.target.value);
              setPreviewSummary(null);
            }}
            disabled={previewing || applying}
          />
          {errorMessage ? <Alert severity="error">{errorMessage}</Alert> : null}
          {previewSummary ? (
            <Alert severity={previewSummary.dry_run ? "info" : "success"}>
              <Typography variant="body2" sx={{ fontWeight: 600 }}>
                {t(
                  previewSummary.dry_run
                    ? "校验通过（Dry Run 预览，尚未写入）"
                    : "配置已恢复生效",
                )}
              </Typography>
              <Typography variant="caption" component="div" sx={{ mt: 0.5 }}>
                {t(
                  "运行时设置 {{settings}} · 新增渠道 {{created}} · 更新渠道 {{updated}} · 新增地址 {{endpoints}} · 新增密钥 {{keys}} · 路由策略 {{routes}} · 价格 {{prices}}",
                  {
                    settings: previewSummary.runtime_settings_updated,
                    created: previewSummary.upstreams_created,
                    updated: previewSummary.upstreams_updated,
                    endpoints: previewSummary.endpoints_added,
                    keys: previewSummary.keys_added,
                    routes: previewSummary.routes_saved,
                    prices: previewSummary.prices_upserted,
                  },
                )}
              </Typography>
              {previewSummary.warnings.length > 0 ? (
                <Typography
                  variant="caption"
                  component="div"
                  color="warning.main"
                  sx={{ mt: 0.5 }}
                >
                  {t("提示：{{warnings}}", {
                    warnings: previewSummary.warnings.join("；"),
                  })}
                </Typography>
              ) : null}
            </Alert>
          ) : null}
          <Stack
            direction="row"
            spacing={1}
            sx={{ justifyContent: "flex-end", flexWrap: "wrap" }}
          >
            <Button
              type="button"
              variant="outlined"
              size="small"
              loading={previewing}
              disabled={applying || !rawJson.trim()}
              onClick={() => void handlePreview()}
            >
              {t("校验预览 (Dry Run)")}
            </Button>
            <Button
              type="button"
              size="small"
              disabled={previewing || applying || !rawJson.trim()}
              onClick={() => {
                setErrorMessage(null);
                if (parseBackupDocument()) {
                  setConfirmOpen(true);
                }
              }}
            >
              {t("恢复配置")}
            </Button>
          </Stack>
        </Box>
      </CardContent>

      <Dialog
        open={confirmOpen}
        onClose={applying ? undefined : () => setConfirmOpen(false)}
        aria-label={t("确认恢复配置")}
      >
        <DialogTitle>{t("确认恢复配置")}</DialogTitle>
        <DialogContent>
          {errorMessage ? (
            <Alert severity="error" sx={{ mb: 1.5 }}>
              {errorMessage}
            </Alert>
          ) : null}
          <DialogContentText>
            {t(
              "将按名称合并更新上游渠道、运行时设置、路由策略与模型价格（已存在的脱敏密钥不会被覆盖）。建议先执行校验预览再确认应用。",
            )}
          </DialogContentText>
        </DialogContent>
        <DialogActions>
          <Button
            type="button"
            variant="outlined"
            disabled={applying}
            onClick={() => setConfirmOpen(false)}
          >
            {t("取消")}
          </Button>
          <Button
            type="button"
            color="primary"
            loading={applying}
            onClick={() => void handleApply()}
          >
            {t("确认应用恢复")}
          </Button>
        </DialogActions>
      </Dialog>
    </Card>
  );
}

function formatSettingValue(value: RuntimeSettingView["value"]) {
  if (typeof value === "boolean") return value ? "开启" : "关闭";
  if (value === null || value === "") return "—";
  if (typeof value === "object") return JSON.stringify(value);
  return String(value);
}
