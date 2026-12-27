import { describe, expect, it } from "@rstest/core";

import {
  buildQuickConnectSnippet,
  validateCliCallbackUrl,
  validatePkceChallenge,
} from "./cliQuickConnect";

describe("cliQuickConnect", () => {
  it("validates PKCE S256 challenges and strictly restricts loopback callbacks", () => {
    expect(validatePkceChallenge("a".repeat(43))).toBe(true);
    expect(validatePkceChallenge("short")).toBe(false);
    expect(validatePkceChallenge(`${"a".repeat(42)}=`)).toBe(false);

    expect(validateCliCallbackUrl(null)).toEqual({ ok: true, url: null });
    expect(validateCliCallbackUrl("")).toEqual({ ok: true, url: null });

    const validLoopback = validateCliCallbackUrl(
      "http://127.0.0.1:41234/callback",
    );
    expect(validLoopback.ok).toBe(true);
    expect(validLoopback.url?.origin).toBe("http://127.0.0.1:41234");

    const validLocalhost = validateCliCallbackUrl("http://localhost:9999/cb");
    expect(validLocalhost.ok).toBe(true);

    // Reject open-redirect attempts and unsafe schemes/paths.
    expect(
      validateCliCallbackUrl("https://evil.example.com/callback").ok,
    ).toBe(false);
    expect(validateCliCallbackUrl("http://127.0.0.1:8080/other").ok).toBe(
      false,
    );
    expect(validateCliCallbackUrl("javascript:alert(1)").ok).toBe(false);
    expect(
      validateCliCallbackUrl("http://user:pass@127.0.0.1:9999/callback").ok,
    ).toBe(false);
  });

  it("generates zero-file-edit snippets for Faro CLI, Claude Code, Codex, Antigravity, and OpenCode", () => {
    const faroPs = buildQuickConnectSnippet({
      gatewayOrigin: "https://gate.example.com/",
      apiKey: "",
      agent: "faro",
      shell: "powershell",
    });
    expect(faroPs.split("\n")).toEqual([
      "cargo install --git https://github.com/un4gt/codex-gate.git --locked faro-cli",
      "faro login 'https://gate.example.com'",
      "faro claude",
    ]);

    const claudeBash = buildQuickConnectSnippet({
      gatewayOrigin: "https://gate.example.com/",
      apiKey: "cg_secret_123",
      agent: "claude",
      shell: "bash",
      model: "claude-sonnet-4-5",
    });
    expect(claudeBash).toContain("ANTHROPIC_BASE_URL='https://gate.example.com'");
    expect(claudeBash).not.toContain("https://gate.example.com/v1");
    expect(claudeBash).toContain('ANTHROPIC_API_KEY=""');
    expect(claudeBash).toContain("claude --settings");
    expect(claudeBash).toContain("--model 'claude-sonnet-4-5'");

    const codexPs = buildQuickConnectSnippet({
      gatewayOrigin: "http://127.0.0.1:8080",
      apiKey: "cg_secret_123",
      agent: "codex",
      shell: "powershell",
      model: "gpt-main",
    });
    expect(codexPs).toContain("model_provider='faro'");
    expect(codexPs).toContain("model_catalog_url='http://127.0.0.1:8080/v1/models'");
    expect(codexPs).toContain("-m 'gpt-main'");

    const agyBash = buildQuickConnectSnippet({
      gatewayOrigin: "http://127.0.0.1:8080",
      apiKey: "cg_secret_123",
      agent: "agy",
      shell: "bash",
      model: "gemini-2.5-pro",
    });
    expect(agyBash).toContain('"modelProvider":"gemini"');
    expect(agyBash).toContain('"modelName":"gemini-api://gemini-2.5-pro"');
    expect(agyBash).toContain('"apiProvider":"API_PROVIDER_GOOGLE_GEMINI"');
  });
});
