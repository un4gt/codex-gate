import CheckCircleOutlined from "@mui/icons-material/CheckCircleOutlined";
import ContentCopyOutlined from "@mui/icons-material/ContentCopyOutlined";
import DevicesOutlined from "@mui/icons-material/DevicesOutlined";
import OpenInNewOutlined from "@mui/icons-material/OpenInNewOutlined";
import Alert from "@mui/material/Alert";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Checkbox from "@mui/material/Checkbox";
import Chip from "@mui/material/Chip";
import Divider from "@mui/material/Divider";
import FormControl from "@mui/material/FormControl";
import FormControlLabel from "@mui/material/FormControlLabel";
import FormHelperText from "@mui/material/FormHelperText";
import InputLabel from "@mui/material/InputLabel";
import ListItemText from "@mui/material/ListItemText";
import MenuItem from "@mui/material/MenuItem";
import Paper from "@mui/material/Paper";
import Select from "@mui/material/Select";
import Stack from "@mui/material/Stack";
import TextField from "@mui/material/TextField";
import Typography from "@mui/material/Typography";
import { useEffect, useMemo, useState, type FormEvent } from "react";
import { useNavigate, useSearchParams } from "react-router";

import { approveCliAuth } from "@/lib/api";
import {
  validateCliCallbackUrl,
  validatePkceChallenge,
} from "@/lib/cliQuickConnect";
import { useI18n } from "@/lib/i18n";
import type {
  ApproveCliAuthResponse,
  ConnectionSettings,
  ProviderWorkspace,
} from "@/lib/types";

interface CliAuthPageProps {
  settings: ConnectionSettings;
  providers: ProviderWorkspace[];
  onRefresh: (successMessage?: string) => Promise<void>;
  onMessage: (message: string) => void;
  onRedirect?: (url: string) => void;
}

function defaultDeviceKeyName(deviceParam: string | null): string {
  const cleaned = (deviceParam ?? "")
    .trim()
    .replace(/[^A-Za-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
  return cleaned ? `cli-${cleaned}` : "faro-cli";
}

export function CliAuthPage(props: CliAuthPageProps) {
  const { t } = useI18n();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();

  const codeChallenge = searchParams.get("code_challenge")?.trim() ?? "";
  const challengeMethod =
    searchParams.get("code_challenge_method")?.trim() || "S256";
  const callbackRaw = searchParams.get("callback_url");
  const stateParam = searchParams.get("state")?.trim() ?? "";
  const deviceParam = searchParams.get("device");

  const challengeValid =
    challengeMethod === "S256" && validatePkceChallenge(codeChallenge);
  const callbackCheck = useMemo(
    () => validateCliCallbackUrl(callbackRaw),
    [callbackRaw],
  );
  const requestValid = challengeValid && callbackCheck.ok;

  const enabledProviderIds = useMemo(
    () =>
      props.providers
        .filter((item) => item.provider.enabled)
        .map((item) => item.provider.id),
    [props.providers],
  );

  const [name, setName] = useState(() => defaultDeviceKeyName(deviceParam));
  const [allowedProviderIds, setAllowedProviderIds] = useState<number[]>(
    () => enabledProviderIds,
  );
  const [providersTouched, setProvidersTouched] = useState(false);
  const [expiresHours, setExpiresHours] = useState("");
  const [costLimitUsd, setCostLimitUsd] = useState("");
  const [logEnabled, setLogEnabled] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [approved, setApproved] = useState<{
    result: ApproveCliAuthResponse;
    redirectUrl: string | null;
  } | null>(null);

  useEffect(() => {
    if (!providersTouched && enabledProviderIds.length > 0) {
      setAllowedProviderIds(enabledProviderIds);
    }
  }, [enabledProviderIds, providersTouched]);

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy || !requestValid) return;
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError(t("请填写设备密钥名称。"));
      return;
    }

    let expiresAtMs: number | null = null;
    if (expiresHours.trim()) {
      const hours = Number(expiresHours.trim());
      if (!Number.isFinite(hours) || hours <= 0) {
        setError(t("有效时长必须是大于 0 的数字。"));
        return;
      }
      expiresAtMs = Math.round(Date.now() + hours * 3_600_000);
    }

    let usageLimit: { kind: "cost_usd"; value: string } | null = null;
    if (costLimitUsd.trim()) {
      const parsed = Number(costLimitUsd.trim());
      if (!Number.isFinite(parsed) || parsed <= 0) {
        setError(t("费用上限必须是大于 0 的数字。"));
        return;
      }
      usageLimit = { kind: "cost_usd", value: costLimitUsd.trim() };
    }

    setBusy(true);
    setError(null);
    try {
      const result = await approveCliAuth(props.settings, {
        code_challenge: codeChallenge,
        code_challenge_method: "S256",
        name: trimmedName,
        enabled: true,
        log_enabled: logEnabled,
        expires_at_ms: expiresAtMs,
        usage_limit: usageLimit,
        allowed_provider_ids:
          props.providers.length > 0 ? allowedProviderIds : undefined,
      });

      let redirectUrl: string | null = null;
      if (callbackCheck.url) {
        const target = new URL(callbackCheck.url.toString());
        target.searchParams.set("code", result.code);
        if (stateParam) target.searchParams.set("state", stateParam);
        redirectUrl = target.toString();
      }
      setApproved({ result, redirectUrl });
      void props.onRefresh();
      if (redirectUrl) {
        const redirectFn =
          props.onRedirect ?? ((url: string) => window.location.assign(url));
        redirectFn(redirectUrl);
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Box sx={{ maxWidth: 600, mx: "auto", py: 1 }}>
      <Paper variant="outlined" sx={{ p: { xs: 2.5, sm: 3.5 }, borderRadius: 2 }}>
        <Stack spacing={2.5}>
          <Stack direction="row" spacing={1.5} sx={{ alignItems: "center" }}>
            <DevicesOutlined color="primary" />
            <Box sx={{ minWidth: 0 }}>
              <Typography component="h2" variant="h2">
                {t("授权 Faro CLI 登录")}
              </Typography>
              <Typography variant="caption" color="text.secondary">
                {t(
                  "批准后将为此终端签发一枚受控访问密钥，管理员口令不会下发到设备。",
                )}
              </Typography>
            </Box>
          </Stack>

          {!challengeValid ? (
            <Alert severity="error">
              {t(
                "缺少有效的 PKCE 参数（需要 S256 code_challenge）。请从终端执行 faro login 重新发起授权。",
              )}
            </Alert>
          ) : null}

          {!callbackCheck.ok ? (
            <Alert severity="error">
              {t(
                "回调地址不安全：仅允许本机回环地址（http://127.0.0.1 或 http://localhost），已阻止重定向。",
              )}
            </Alert>
          ) : null}

          {error ? <Alert severity="error">{error}</Alert> : null}

          {approved ? (
            <Stack spacing={2}>
              <Alert icon={<CheckCircleOutlined />} severity="success">
                {approved.redirectUrl
                  ? t(
                      "已批准设备登录，正在返回本机 CLI；如未自动跳转，可点击下方按钮或复制授权码。",
                    )
                  : t(
                      "已生成一次性授权码（5 分钟内有效），请复制并粘贴回终端完成登录。",
                    )}
              </Alert>

              <Paper
                variant="outlined"
                sx={{ p: 2, borderRadius: 1.5, bgcolor: "action.hover" }}
              >
                <Typography variant="caption" color="text.secondary">
                  {t("一次性授权码")}
                </Typography>
                <Typography
                  component="code"
                  sx={{
                    display: "block",
                    mt: 0.75,
                    wordBreak: "break-all",
                    fontFamily: "monospace",
                    fontSize: 13,
                  }}
                >
                  {approved.result.code}
                </Typography>
              </Paper>

              <Stack direction="row" spacing={1} sx={{ flexWrap: "wrap" }}>
                <Button
                  variant="contained"
                  onClick={() =>
                    void navigator.clipboard
                      .writeText(approved.result.code)
                      .then(() => props.onMessage(t("授权码已复制。")))
                  }
                >
                  <ContentCopyOutlined fontSize="small" />
                  {t("复制授权码")}
                </Button>
                {approved.redirectUrl ? (
                  <Button
                    variant="outlined"
                    onClick={() => {
                      const redirectFn =
                        props.onRedirect ??
                        ((url: string) => window.location.assign(url));
                      redirectFn(approved.redirectUrl!);
                    }}
                  >
                    <OpenInNewOutlined fontSize="small" />
                    {t("返回本机 CLI")}
                  </Button>
                ) : null}
                <Button variant="text" onClick={() => void navigate("/keys")}>
                  {t("查看访问密钥")}
                </Button>
              </Stack>
            </Stack>
          ) : (
            <Box
              component="form"
              onSubmit={(event) => void handleSubmit(event)}
              sx={{ display: "grid", gap: 2 }}
            >
              <Stack
                direction="row"
                spacing={1}
                sx={{ flexWrap: "wrap", alignItems: "center" }}
              >
                <Chip
                  size="small"
                  variant="outlined"
                  label={
                    callbackCheck.url
                      ? t("回环回调：{{origin}}", {
                          origin: callbackCheck.url.origin,
                        })
                      : t("无浏览器模式（手动粘贴授权码）")
                  }
                />
                {deviceParam ? (
                  <Chip
                    size="small"
                    variant="filled"
                    label={t("设备：{{device}}", { device: deviceParam })}
                  />
                ) : null}
              </Stack>

              <Divider />

              <TextField
                label={t("设备密钥名称")}
                value={name}
                required
                disabled={busy || !requestValid}
                onChange={(event) => setName(event.target.value)}
                helperText={t(
                  "该名称将显示在「访问密钥」列表中，方便按设备查看用量或随时吊销。",
                )}
              />

              {props.providers.length > 0 ? (
                <FormControl fullWidth disabled={busy || !requestValid}>
                  <InputLabel id="cli-auth-providers-label">
                    {t("允许使用的上游")}
                  </InputLabel>
                  <Select
                    labelId="cli-auth-providers-label"
                    label={t("允许使用的上游")}
                    multiple
                    value={allowedProviderIds}
                    onChange={(event) => {
                      setProvidersTouched(true);
                      const next = event.target.value;
                      setAllowedProviderIds(
                        typeof next === "string"
                          ? next.split(",").map(Number)
                          : next.map(Number),
                      );
                    }}
                    renderValue={(selected) =>
                      props.providers
                        .filter((item) => selected.includes(item.provider.id))
                        .map((item) => item.provider.name)
                        .join(", ") || t("未选择任何上游")
                    }
                  >
                    {props.providers.map(({ provider }) => (
                      <MenuItem key={provider.id} value={provider.id}>
                        <Checkbox
                          checked={allowedProviderIds.includes(provider.id)}
                        />
                        <ListItemText
                          primary={provider.name}
                          secondary={
                            provider.enabled ? undefined : t("当前已停用")
                          }
                        />
                      </MenuItem>
                    ))}
                  </Select>
                  <FormHelperText>
                    {t("默认勾选全部已启用上游；可按需收窄该设备的访问范围。")}
                  </FormHelperText>
                </FormControl>
              ) : null}

              <Box
                sx={{
                  display: "grid",
                  gridTemplateColumns: { xs: "1fr", sm: "1fr 1fr" },
                  gap: 1.5,
                }}
              >
                <TextField
                  label={t("有效时长（小时，留空不过期）")}
                  type="number"
                  value={expiresHours}
                  disabled={busy || !requestValid}
                  slotProps={{ htmlInput: { min: 1, step: "any" } }}
                  onChange={(event) => setExpiresHours(event.target.value)}
                />
                <TextField
                  label={t("费用上限（USD，留空不限）")}
                  type="number"
                  value={costLimitUsd}
                  disabled={busy || !requestValid}
                  slotProps={{ htmlInput: { min: 0.01, step: "any" } }}
                  onChange={(event) => setCostLimitUsd(event.target.value)}
                />
              </Box>

              <FormControlLabel
                control={
                  <Checkbox
                    checked={logEnabled}
                    disabled={busy || !requestValid}
                    onChange={(_, checked) => setLogEnabled(checked)}
                  />
                }
                label={t("记录请求元数据")}
              />

              <Stack
                direction="row"
                spacing={1.25}
                sx={{ justifyContent: "flex-end", pt: 0.5 }}
              >
                <Button
                  variant="outlined"
                  disabled={busy}
                  onClick={() => void navigate("/keys")}
                >
                  {t("取消")}
                </Button>
                <Button
                  type="submit"
                  variant="contained"
                  loading={busy}
                  disabled={busy || !requestValid}
                >
                  {t("批准并签发设备密钥")}
                </Button>
              </Stack>
            </Box>
          )}
        </Stack>
      </Paper>
    </Box>
  );
}
