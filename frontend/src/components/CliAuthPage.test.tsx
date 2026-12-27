import CssBaseline from "@mui/material/CssBaseline";
import { ThemeProvider } from "@mui/material/styles";
import { afterEach, beforeEach, describe, expect, it, rstest } from "@rstest/core";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Route, Routes } from "react-router";

import { CliAuthPage } from "@/components/CliAuthPage";
import { initializeI18n } from "@/lib/i18n";
import type { ProviderWorkspace } from "@/lib/types";
import { theme } from "@/theme";

const VALID_CHALLENGE = "A".repeat(43);

function mockProvider(): ProviderWorkspace {
  return {
    provider: {
      id: 7,
      name: "Provider A",
      provider_type: "openai_compatible",
      enabled: true,
      priority: 100,
      weight: 1,
      supports_include_usage: true,
      websocket_enabled: false,
      beta_features: [],
      request_overrides: { headers: [], body: [] },
      key_selection_strategy: "round_robin",
      max_attempts: 2,
      max_concurrency: null,
      circuit_breaker_enabled: true,
      circuit_breaker_failure_threshold: 3,
      circuit_breaker_open_ms: 30000,
      circuit_breaker_half_open_success_threshold: 1,
      groups: [],
    },
    endpoints: [],
    keys: [],
  };
}

describe("CliAuthPage", () => {
  const fetchMock = rstest.fn<typeof fetch>();
  const consoleError = rstest.spyOn(console, "error");

  beforeEach(() => {
    window.localStorage.setItem("faro_locale", "en");
    initializeI18n();
    fetchMock.mockReset();
    consoleError.mockClear();
    globalThis.fetch = fetchMock;
  });

  afterEach(() => {
    cleanup();
  });

  it("approves a valid PKCE request and redirects to the loopback callback with code and state", async () => {
    let savedPayload: Record<string, unknown> | null = null;
    fetchMock.mockImplementation(async (input, init) => {
      if (String(input).endsWith("/api/v1/cli-auth/approve")) {
        savedPayload = JSON.parse(String(init?.body));
        return new Response(
          JSON.stringify({ code: "faro_auth_xyz123", expires_at_ms: 9999999 }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      }
      return new Response("[]", {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    });

    const redirected: string[] = [];
    render(
      <ThemeProvider theme={theme} defaultMode="light">
        <CssBaseline />
        <MemoryRouter
          initialEntries={[
            `/cli-auth?code_challenge=${VALID_CHALLENGE}&code_challenge_method=S256&callback_url=${encodeURIComponent("http://127.0.0.1:43210/callback")}&state=csrf99&device=macbook-pro`,
          ]}
        >
          <Routes>
            <Route
              path="/cli-auth"
              element={
                <CliAuthPage
                  settings={{
                    apiBase: "http://127.0.0.1:8080",
                    adminToken: "admin-secret",
                  }}
                  providers={[mockProvider()]}
                  onRefresh={async () => undefined}
                  onMessage={() => undefined}
                  onRedirect={(url) => redirected.push(url)}
                />
              }
            />
          </Routes>
        </MemoryRouter>
      </ThemeProvider>,
    );

    expect(
      screen.getByDisplayValue("cli-macbook-pro"),
    ).toBeTruthy();
    fireEvent.click(
      screen.getByRole("button", { name: "Approve & Issue Device Key" }),
    );

    await waitFor(() => expect(savedPayload).not.toBeNull());
    expect(savedPayload).toMatchObject({
      code_challenge: VALID_CHALLENGE,
      code_challenge_method: "S256",
      name: "cli-macbook-pro",
      enabled: true,
      log_enabled: true,
      allowed_provider_ids: [7],
    });
    expect(redirected).toEqual([
      "http://127.0.0.1:43210/callback?code=faro_auth_xyz123&state=csrf99",
    ]);
    expect(consoleError).not.toHaveBeenCalled();
  });

  it("blocks non-loopback callback URLs to prevent open redirects", () => {
    render(
      <ThemeProvider theme={theme} defaultMode="light">
        <CssBaseline />
        <MemoryRouter
          initialEntries={[
            `/cli-auth?code_challenge=${VALID_CHALLENGE}&callback_url=${encodeURIComponent("https://attacker.example/callback")}`,
          ]}
        >
          <Routes>
            <Route
              path="/cli-auth"
              element={
                <CliAuthPage
                  settings={{
                    apiBase: "http://127.0.0.1:8080",
                    adminToken: "admin-secret",
                  }}
                  providers={[mockProvider()]}
                  onRefresh={async () => undefined}
                  onMessage={() => undefined}
                />
              }
            />
          </Routes>
        </MemoryRouter>
      </ThemeProvider>,
    );

    expect(
      screen.getByText(
        "Unsafe callback URL: only local loopback callbacks (http://127.0.0.1 or http://localhost) are allowed.",
      ),
    ).toBeTruthy();
    const approveBtn = screen.getByRole("button", {
      name: "Approve & Issue Device Key",
    }) as HTMLButtonElement;
    expect(approveBtn.disabled).toBe(true);
    expect(consoleError).not.toHaveBeenCalled();
  });
});
