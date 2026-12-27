import ContentCopyOutlined from "@mui/icons-material/ContentCopyOutlined";
import TerminalOutlined from "@mui/icons-material/TerminalOutlined";
import Box from "@mui/material/Box";
import Button from "@mui/material/Button";
import Paper from "@mui/material/Paper";
import Stack from "@mui/material/Stack";
import Tab from "@mui/material/Tab";
import Tabs from "@mui/material/Tabs";
import TextField from "@mui/material/TextField";
import ToggleButton from "@mui/material/ToggleButton";
import ToggleButtonGroup from "@mui/material/ToggleButtonGroup";
import Typography from "@mui/material/Typography";
import { useMemo, useState } from "react";

import {
  buildQuickConnectSnippet,
  normalizeGatewayOrigin,
  type QuickConnectAgent,
  type QuickConnectShell,
} from "@/lib/cliQuickConnect";
import { useI18n } from "@/lib/i18n";

interface ClientQuickConnectPanelProps {
  gatewayBase: string;
  apiKey?: string;
  onMessage: (message: string) => void;
}

const AGENT_TABS: Array<{ id: QuickConnectAgent; label: string }> = [
  { id: "faro", label: "Faro CLI" },
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "agy", label: "Antigravity" },
  { id: "opencode", label: "OpenCode" },
  { id: "env", label: "环境变量" },
];

export function ClientQuickConnectPanel(props: ClientQuickConnectPanelProps) {
  const { t } = useI18n();
  const [agent, setAgent] = useState<QuickConnectAgent>("faro");
  const [shell, setShell] = useState<QuickConnectShell>(() =>
    typeof navigator !== "undefined" &&
    navigator.userAgent.toLowerCase().includes("windows")
      ? "powershell"
      : "bash",
  );
  const [model, setModel] = useState("");

  const gatewayOrigin = useMemo(
    () =>
      normalizeGatewayOrigin(
        props.gatewayBase,
        typeof window !== "undefined" ? window.location.origin : undefined,
      ),
    [props.gatewayBase],
  );

  const snippet = useMemo(
    () =>
      buildQuickConnectSnippet({
        gatewayOrigin,
        apiKey: props.apiKey ?? "",
        agent,
        shell,
        model,
      }),
    [agent, gatewayOrigin, model, props.apiKey, shell],
  );

  return (
    <Paper
      variant="outlined"
      sx={{ p: 2, borderRadius: 2, display: "grid", gap: 1.5 }}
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
        <Stack direction="row" spacing={1} sx={{ alignItems: "center" }}>
          <TerminalOutlined fontSize="small" color="primary" />
          <Typography variant="subtitle2">
            {t("免改配置一键接入")}
          </Typography>
        </Stack>
        <ToggleButtonGroup
          exclusive
          size="small"
          value={shell}
          aria-label={t("终端类型")}
          onChange={(_, next: QuickConnectShell | null) => {
            if (next) setShell(next);
          }}
        >
          <ToggleButton value="bash">Bash / Zsh</ToggleButton>
          <ToggleButton value="powershell">PowerShell</ToggleButton>
        </ToggleButtonGroup>
      </Box>

      <Tabs
        value={agent}
        variant="scrollable"
        scrollButtons="auto"
        aria-label={t("客户端接入方式")}
        onChange={(_, next: QuickConnectAgent) => setAgent(next)}
        sx={{ minHeight: 36, "& .MuiTab-root": { minHeight: 36, py: 0.5 } }}
      >
        {AGENT_TABS.map((item) => (
          <Tab key={item.id} value={item.id} label={t(item.label)} />
        ))}
      </Tabs>

      {agent !== "env" ? (
        <TextField
          size="small"
          label={t("默认模型（可选）")}
          placeholder={t("例如 gpt-main、claude-sonnet-4-5")}
          value={model}
          onChange={(event) => setModel(event.target.value)}
        />
      ) : null}

      <Paper
        variant="outlined"
        sx={{
          p: 1.5,
          borderRadius: 1.5,
          bgcolor: "action.hover",
          overflowX: "auto",
        }}
      >
        <Box
          component="pre"
          sx={{
            m: 0,
            fontFamily: "monospace",
            fontSize: 12,
            lineHeight: 1.55,
            whiteSpace: "pre",
          }}
        >
          {snippet}
        </Box>
      </Paper>

      <Box
        sx={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 1,
        }}
      >
        <Typography variant="caption" color="text.secondary">
          {agent === "faro"
            ? t("请先安装 Rust 和 Cargo。登录网关后，即可用 Faro CLI 启动已安装的编码代理。")
            : props.apiKey
              ? t("仅当前会话生效，不会修改你本地已有的代理配置文件。")
              : t("请将 <YOUR_FARO_API_KEY> 替换为有效访问密钥，或使用 Faro CLI 浏览器登录。")}
        </Typography>
        <Button
          type="button"
          size="small"
          variant="outlined"
          onClick={() =>
            void navigator.clipboard
              .writeText(snippet)
              .then(() => props.onMessage(t("接入命令已复制。")))
          }
        >
          <ContentCopyOutlined fontSize="small" />
          {t("复制命令")}
        </Button>
      </Box>
    </Paper>
  );
}
