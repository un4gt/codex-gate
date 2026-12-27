/**
 * THROWAWAY UI PROTOTYPE DATA & TOKENS — DEV ONLY.
 * Grounded in `atopos31/llmio`'s exact design principles ("仪器感 / 有生命 / 不喧哗",
 * tight 6px/8px radii, compact 28px controls, monospace tabular readings, single accent,
 * icon+text StatusMark) fused with Faro's Pharos (Alexandria ancient lighthouse) identity
 * on top of Faro's existing MUI + MUI X Charts stack.
 */

export type PharosNavKey =
  | "overview"
  | "logs"
  | "receipts"
  | "upstreams"
  | "models"
  | "oauth"
  | "keys"
  | "settings";

export type PharosPeriod = "today" | "24h" | "7d" | "30d";

export interface PharosPalette {
  bg: string;
  surface: string;
  sidebar: string;
  subtle: string;
  hover: string;
  ink: string;
  muted: string;
  border: string;
  primary: string;
  primaryFg: string;
  primarySoft: string;
  /** Dataviz fixed categorical slots (CVD-safe, matching llmio's discipline) */
  s1Blue: string;
  s2Copper: string;
  s3Teal: string;
  s4Amber: string;
  s6Green: string;
  s8Red: string;
  /** WCAG >= 4.5:1 status text colors */
  goodInk: string;
  warnInk: string;
  critInk: string;
}

export function getPharosPalette(
  _variant: "A" | "B" | "C",
  mode: "light" | "dark",
): PharosPalette {
  if (mode === "dark") {
    return {
      bg: "#15171c",
      surface: "#1c1f26",
      sidebar: "#181a20",
      subtle: "#232730",
      hover: "#292e38",
      ink: "#f1f3f7",
      muted: "#949ca9",
      border: "#2b303a",
      primary: "#da8844",
      primaryFg: "#190f09",
      primarySoft: "rgba(218, 136, 68, 0.15)",
      s1Blue: "#6789f0",
      s2Copper: "#d9743a",
      s3Teal: "#16a99b",
      s4Amber: "#d49b27",
      s6Green: "#2aa85e",
      s8Red: "#e26a6a",
      goodInk: "#4cc44c",
      warnInk: "#e2b355",
      critInk: "#e57272",
    };
  }

  // Light mode: Pharos warm limestone neutrals + single restrained Torch Bronze accent (#b25500)
  return {
    bg: "#fafaf8",
    surface: "#ffffff",
    sidebar: "#f5f4f0",
    subtle: "#f3f2ee",
    hover: "#eceae3",
    ink: "#1d2028",
    muted: "#707784",
    border: "#e7e5de",
    primary: "#b25500",
    primaryFg: "#fffbf4",
    primarySoft: "rgba(178, 85, 0, 0.08)",
    s1Blue: "#3b5fdc",
    s2Copper: "#c2631c",
    s3Teal: "#0d9488",
    s4Amber: "#b5830c",
    s6Green: "#187d39",
    s8Red: "#cf4444",
    goodInk: "#0d6e0d",
    warnInk: "#7a5200",
    critInk: "#b02a2a",
  };
}

export interface PharosBucket {
  time: string;
  success: number;
  failed: number;
  running: number;
  freshInput: number;
  cachedRead: number;
  output: number;
  costUsd: number;
}

export interface PharosUpstreamRow {
  id: number;
  name: string;
  protocol: "openai_responses" | "anthropic" | "gemini" | "codex_oauth" | "openai_chat";
  protocolLabel: string;
  baseUrl: string;
  proxy: string;
  multiplier: string;
  strategy: string;
  keyCount: number;
  healthyKeys: number;
  status: "good" | "warning" | "error";
  latencyMs: number;
  probeText?: string;
}

export interface PharosRouteRow {
  id: string;
  model: string;
  note: string;
  strategy: "Ordered" | "RoundRobin" | "Weighted";
  fallback: boolean;
  timeoutSec: number;
  retries: number;
  targets: Array<{ provider: string; upstreamModel: string }>;
}

export interface PharosKeyRow {
  id: number;
  name: string;
  enabled: boolean;
  spend5h: number;
  limit5h: number | null;
  spendDay: number;
  limitDay: number | null;
  rpm: string;
  concurrency: string;
  requests: number;
  lastUsed: string;
}

export interface PharosLogSample {
  id: string;
  time: string;
  alias: string;
  upstreamModel: string;
  provider: string;
  keyName: string;
  status: "good" | "warning" | "error";
  httpCode: number;
  ttftSec: number;
  tps: number;
  tokens: string;
  costUsd: number;
  note?: string;
}

export const PHAROS_BUCKETS: PharosBucket[] = [
  { time: "01:00", success: 42, failed: 0, running: 0, freshInput: 180, cachedRead: 420, output: 64, costUsd: 0.42 },
  { time: "02:30", success: 28, failed: 0, running: 0, freshInput: 120, cachedRead: 310, output: 41, costUsd: 0.29 },
  { time: "04:00", success: 35, failed: 1, running: 0, freshInput: 150, cachedRead: 390, output: 53, costUsd: 0.36 },
  { time: "05:30", success: 64, failed: 0, running: 0, freshInput: 280, cachedRead: 710, output: 96, costUsd: 0.68 },
  { time: "07:00", success: 118, failed: 1, running: 0, freshInput: 520, cachedRead: 1380, output: 185, costUsd: 1.28 },
  { time: "08:30", success: 196, failed: 2, running: 0, freshInput: 860, cachedRead: 2450, output: 312, costUsd: 2.19 },
  { time: "10:00", success: 264, failed: 1, running: 0, freshInput: 1140, cachedRead: 3290, output: 428, costUsd: 3.04 },
  { time: "11:30", success: 228, failed: 0, running: 0, freshInput: 980, cachedRead: 2840, output: 362, costUsd: 2.58 },
  { time: "13:00", success: 174, failed: 1, running: 0, freshInput: 740, cachedRead: 2120, output: 274, costUsd: 1.94 },
  { time: "14:30", success: 248, failed: 3, running: 0, freshInput: 1090, cachedRead: 3110, output: 398, costUsd: 2.86 },
  { time: "15:30", success: 215, failed: 0, running: 0, freshInput: 920, cachedRead: 2680, output: 344, costUsd: 2.41 },
  { time: "16:20", success: 189, failed: 1, running: 2, freshInput: 810, cachedRead: 2390, output: 306, costUsd: 2.15 },
];

export const INITIAL_UPSTREAMS: PharosUpstreamRow[] = [
  {
    id: 1,
    name: "Codex Team Pool",
    protocol: "codex_oauth",
    protocolLabel: "codex-oauth",
    baseUrl: "https://chatgpt.com/backend-api/codex",
    proxy: "socks5h://127.0.0.1:1080",
    multiplier: "0.5x",
    strategy: "按剩余额度优先",
    keyCount: 4,
    healthyKeys: 4,
    status: "good",
    latencyMs: 340,
    probeText: "gpt-5.4 · 首包 0.28s",
  },
  {
    id: 2,
    name: "Anthropic Main",
    protocol: "anthropic",
    protocolLabel: "anthropic",
    baseUrl: "https://api.anthropic.com",
    proxy: "继承全局 HTTP",
    multiplier: "1.0x",
    strategy: "按会话轮询",
    keyCount: 3,
    healthyKeys: 3,
    status: "good",
    latencyMs: 490,
    probeText: "claude-sonnet-4-5 · 首包 0.41s",
  },
  {
    id: 3,
    name: "Gemini Native",
    protocol: "gemini",
    protocolLabel: "gemini",
    baseUrl: "https://generativelanguage.googleapis.com",
    proxy: "direct",
    multiplier: "0.8x",
    strategy: "按请求轮询",
    keyCount: 3,
    healthyKeys: 3,
    status: "good",
    latencyMs: 260,
    probeText: "gemini-2.5-flash · 首包 0.22s",
  },
  {
    id: 4,
    name: "DeepSeek Silicon",
    protocol: "openai_chat",
    protocolLabel: "openai",
    baseUrl: "https://api.siliconflow.cn/v1",
    proxy: "direct",
    multiplier: "0.5x",
    strategy: "按请求轮询",
    keyCount: 3,
    healthyKeys: 2,
    status: "warning",
    latencyMs: 1180,
    probeText: "1 把凭据冷却中",
  },
];

export const INITIAL_ROUTES: PharosRouteRow[] = [
  {
    id: "r1",
    model: "gpt-main",
    note: "主力编码入口：同上游双模型热备，默认不自动降级",
    strategy: "Ordered",
    fallback: false,
    timeoutSec: 120,
    retries: 2,
    targets: [
      { provider: "Codex Team Pool", upstreamModel: "gpt-5.4" },
      { provider: "Codex Team Pool", upstreamModel: "gpt-5.3" },
    ],
  },
  {
    id: "r2",
    model: "claude-sonnet-*",
    note: "通配符规则：主渠道限流时自动回退备用上游",
    strategy: "Ordered",
    fallback: true,
    timeoutSec: 120,
    retries: 2,
    targets: [
      { provider: "Anthropic Main", upstreamModel: "claude-sonnet-4-5" },
      { provider: "DeepSeek Silicon", upstreamModel: "deepseek-v3" },
    ],
  },
  {
    id: "r3",
    model: "gemini-2.5*",
    note: "原生 Gemini 流式与非流式多 Key 轮询",
    strategy: "RoundRobin",
    fallback: false,
    timeoutSec: 90,
    retries: 2,
    targets: [
      { provider: "Gemini Native", upstreamModel: "gemini-2.5-pro" },
      { provider: "Gemini Native", upstreamModel: "gemini-2.5-flash" },
    ],
  },
];

export const INITIAL_KEYS: PharosKeyRow[] = [
  {
    id: 1,
    name: "macbook-claude-code",
    enabled: true,
    spend5h: 2.14,
    limit5h: 10,
    spendDay: 8.62,
    limitDay: 30,
    rpm: "24 / 120",
    concurrency: "1 / 6",
    requests: 842,
    lastUsed: "16:20:11",
  },
  {
    id: 2,
    name: "workstation-codex-cli",
    enabled: true,
    spend5h: 4.35,
    limit5h: 5,
    spendDay: 9.18,
    limitDay: 20,
    rpm: "46 / 60",
    concurrency: "1 / 4",
    requests: 694,
    lastUsed: "16:20:24",
  },
  {
    id: 3,
    name: "ci-regression-bot",
    enabled: true,
    spend5h: 0.64,
    limit5h: null,
    spendDay: 2.4,
    limitDay: 15,
    rpm: "8 / 60",
    concurrency: "0 / 4",
    requests: 265,
    lastUsed: "16:18:02",
  },
];

export const INITIAL_LOGS: PharosLogSample[] = [
  {
    id: "01JPH9K2A",
    time: "16:20:24",
    alias: "gpt-main",
    upstreamModel: "gpt-5.4",
    provider: "Codex Team Pool",
    keyName: "workstation-codex-cli",
    status: "good",
    httpCode: 200,
    ttftSec: 0.28,
    tps: 94.2,
    tokens: "12.4K (缓 9.8K)",
    costUsd: 0.0184,
  },
  {
    id: "01JPH9JXR",
    time: "16:20:11",
    alias: "claude-sonnet-4-5",
    upstreamModel: "claude-sonnet-4-5",
    provider: "Anthropic Main",
    keyName: "macbook-claude-code",
    status: "good",
    httpCode: 200,
    ttftSec: 0.41,
    tps: 78.6,
    tokens: "24.1K (缓 19.2K)",
    costUsd: 0.0342,
  },
  {
    id: "01JPH9H90",
    time: "16:19:47",
    alias: "gemini-2.5-flash",
    upstreamModel: "gemini-2.5-flash",
    provider: "Gemini Native",
    keyName: "ci-regression-bot",
    status: "good",
    httpCode: 200,
    ttftSec: 0.21,
    tps: 142.8,
    tokens: "6.2K",
    costUsd: 0.0041,
  },
  {
    id: "01JPH9F12",
    time: "16:18:35",
    alias: "deepseek-r1",
    upstreamModel: "deepseek-r1",
    provider: "DeepSeek Silicon",
    keyName: "ci-regression-bot",
    status: "error",
    httpCode: 429,
    ttftSec: 1.18,
    tps: 0,
    tokens: "0",
    costUsd: 0,
    note: "upstream_rate_limited (已自动切下一把 Key)",
  },
];
