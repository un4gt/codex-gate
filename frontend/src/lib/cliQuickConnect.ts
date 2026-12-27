export type QuickConnectAgent =
  | "faro"
  | "claude"
  | "codex"
  | "agy"
  | "opencode"
  | "env";

export type QuickConnectShell = "bash" | "powershell";

export interface CallbackUrlCheck {
  ok: boolean;
  url: URL | null;
}

export function validatePkceChallenge(raw: string | null): boolean {
  if (!raw) return false;
  return /^[A-Za-z0-9_-]{43}$/.test(raw.trim());
}

export function validateCliCallbackUrl(raw: string | null): CallbackUrlCheck {
  const trimmed = raw?.trim() ?? "";
  if (!trimmed) return { ok: true, url: null };
  try {
    const parsed = new URL(trimmed);
    const isLoopback =
      parsed.hostname === "127.0.0.1" ||
      parsed.hostname === "localhost" ||
      parsed.hostname === "[::1]";
    const portNum = Number(parsed.port);
    const validPort =
      parsed.port !== "" &&
      Number.isInteger(portNum) &&
      portNum >= 1 &&
      portNum <= 65535;
    const validPath =
      parsed.pathname === "/callback" || parsed.pathname === "/cb";
    if (
      parsed.protocol === "http:" &&
      isLoopback &&
      validPort &&
      validPath &&
      parsed.username === "" &&
      parsed.password === ""
    ) {
      return { ok: true, url: parsed };
    }
    return { ok: false, url: null };
  } catch {
    return { ok: false, url: null };
  }
}

export function normalizeGatewayOrigin(
  apiBase: string,
  fallbackOrigin?: string,
): string {
  const trimmed = apiBase.trim().replace(/\/+$/, "");
  if (trimmed && /^https?:\/\//i.test(trimmed)) {
    return trimmed;
  }
  const fallback = fallbackOrigin?.trim().replace(/\/+$/, "");
  if (fallback && /^https?:\/\//i.test(fallback)) {
    return fallback;
  }
  return "http://127.0.0.1:8080";
}

function shQuote(value: string): string {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

function psQuote(value: string): string {
  return `'${value.replace(/'/g, "''")}'`;
}

export interface QuickConnectParams {
  gatewayOrigin: string;
  apiKey: string;
  agent: QuickConnectAgent;
  shell: QuickConnectShell;
  model?: string;
}

export function buildQuickConnectSnippet(params: QuickConnectParams): string {
  const origin = normalizeGatewayOrigin(params.gatewayOrigin);
  const key = params.apiKey.trim() || "<YOUR_FARO_API_KEY>";
  const model = params.model?.trim() || "";
  const isPs = params.shell === "powershell";

  switch (params.agent) {
    case "faro": {
      const quote = isPs ? psQuote : shQuote;
      const loginCmd = `faro login ${quote(origin)}${params.apiKey.trim() ? " --with-key" : ""}`;
      const runCmd = model
        ? `faro codex --model ${quote(model)}`
        : "faro claude";
      return [
        "cargo install --git https://github.com/un4gt/codex-gate.git --locked faro-cli",
        loginCmd,
        runCmd,
      ].join("\n");
    }

    case "claude": {
      const settingsObj = {
        env: {
          ANTHROPIC_BASE_URL: origin,
          ANTHROPIC_AUTH_TOKEN: key,
          ANTHROPIC_API_KEY: "",
          CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY: "1",
          CLAUDE_CODE_SKIP_FAST_MODE_ORG_CHECK: "1",
        },
      };
      const settingsJson = JSON.stringify(settingsObj);
      const modelFlag = model
        ? ` --model ${isPs ? psQuote(model) : shQuote(model)}`
        : "";
      if (isPs) {
        return [
          `$env:ANTHROPIC_BASE_URL = ${psQuote(origin)}`,
          `$env:ANTHROPIC_AUTH_TOKEN = ${psQuote(key)}`,
          `$env:ANTHROPIC_API_KEY = ''`,
          `$env:CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY = '1'`,
          `claude --settings ${psQuote(settingsJson)}${modelFlag}`,
        ].join("\n");
      }
      return [
        `ANTHROPIC_BASE_URL=${shQuote(origin)} \\`,
        `ANTHROPIC_AUTH_TOKEN=${shQuote(key)} \\`,
        `ANTHROPIC_API_KEY="" \\`,
        `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1 \\`,
        `claude --settings ${shQuote(settingsJson)}${modelFlag}`,
      ].join("\n");
    }

    case "codex": {
      const v1 = `${origin}/v1`;
      const catalog = `${origin}/v1/models`;
      const modelArg = model ? ` -m ${isPs ? psQuote(model) : shQuote(model)}` : "";
      if (isPs) {
        return [
          `$env:FARO_API_KEY = ${psQuote(key)}`,
          `codex \``,
          `  -c "model_provider='faro'" \``,
          `  -c "model_providers.faro.name='Faro'" \``,
          `  -c "model_providers.faro.base_url='${v1}'" \``,
          `  -c "model_providers.faro.model_catalog_url='${catalog}'" \``,
          `  -c "model_providers.faro.wire_api='responses'" \``,
          `  -c "model_providers.faro.env_key='FARO_API_KEY'" \``,
          `  -c "features.api_key_model_discovery=true"${modelArg}`,
        ].join("\n");
      }
      return [
        `FARO_API_KEY=${shQuote(key)} codex \\`,
        `  -c "model_provider='faro'" \\`,
        `  -c "model_providers.faro.name='Faro'" \\`,
        `  -c "model_providers.faro.base_url='${v1}'" \\`,
        `  -c "model_providers.faro.model_catalog_url='${catalog}'" \\`,
        `  -c "model_providers.faro.wire_api='responses'" \\`,
        `  -c "model_providers.faro.env_key='FARO_API_KEY'" \\`,
        `  -c "features.api_key_model_discovery=true"${modelArg}`,
      ].join("\n");
    }

    case "agy": {
      const geminiModel = model || "gemini-2.5-pro";
      const settingsJson = JSON.stringify({
        modelProvider: "gemini",
        customModelsConfig: {
          customModels: {
            [geminiModel]: {
              modelId: geminiModel,
              modelName: `gemini-api://${geminiModel}`,
              label: `Faro / ${geminiModel}`,
              apiProvider: "API_PROVIDER_GOOGLE_GEMINI",
            },
          },
        },
      });
      if (isPs) {
        return [
          `$env:GEMINI_API_KEY = ${psQuote(key)}`,
          `$env:GOOGLE_GEMINI_BASE_URL = ${psQuote(origin)}`,
          `Remove-Item Env:AGY_ADC_AUTH -ErrorAction SilentlyContinue`,
          `agy --settings ${psQuote(settingsJson)} --model ${psQuote(geminiModel)}`,
        ].join("\n");
      }
      return [
        `GEMINI_API_KEY=${shQuote(key)} \\`,
        `GOOGLE_GEMINI_BASE_URL=${shQuote(origin)} \\`,
        `AGY_ADC_AUTH="" \\`,
        `agy --settings ${shQuote(settingsJson)} --model ${shQuote(geminiModel)}`,
      ].join("\n");
    }

    case "opencode": {
      const targetModel = model || "gpt-5.4";
      const configJson = JSON.stringify({
        provider: {
          faro: {
            npm: "@ai-sdk/openai-compatible",
            name: "Faro",
            options: {
              baseURL: `${origin}/v1`,
              apiKey: "{env:FARO_API_KEY}",
            },
            models: {
              [targetModel]: { name: targetModel },
            },
          },
        },
        model: `faro/${targetModel}`,
      });
      if (isPs) {
        return [
          `$env:FARO_API_KEY = ${psQuote(key)}`,
          `$env:OPENCODE_CONFIG_CONTENT = ${psQuote(configJson)}`,
          `opencode`,
        ].join("\n");
      }
      return [
        `FARO_API_KEY=${shQuote(key)} \\`,
        `OPENCODE_CONFIG_CONTENT=${shQuote(configJson)} \\`,
        `opencode`,
      ].join("\n");
    }

    case "env": {
      if (isPs) {
        return [
          `$env:OPENAI_BASE_URL = ${psQuote(`${origin}/v1`)}`,
          `$env:OPENAI_API_KEY = ${psQuote(key)}`,
          `$env:ANTHROPIC_BASE_URL = ${psQuote(origin)}`,
          `$env:ANTHROPIC_AUTH_TOKEN = ${psQuote(key)}`,
          `$env:ANTHROPIC_API_KEY = ''`,
          `$env:GOOGLE_GEMINI_BASE_URL = ${psQuote(origin)}`,
          `$env:GEMINI_API_KEY = ${psQuote(key)}`,
        ].join("\n");
      }
      return [
        `export OPENAI_BASE_URL=${shQuote(`${origin}/v1`)}`,
        `export OPENAI_API_KEY=${shQuote(key)}`,
        `export ANTHROPIC_BASE_URL=${shQuote(origin)}`,
        `export ANTHROPIC_AUTH_TOKEN=${shQuote(key)}`,
        `export ANTHROPIC_API_KEY=""`,
        `export GOOGLE_GEMINI_BASE_URL=${shQuote(origin)}`,
        `export GEMINI_API_KEY=${shQuote(key)}`,
      ].join("\n");
    }
  }
}
