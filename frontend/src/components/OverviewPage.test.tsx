import { StrictMode, type ReactNode } from "react";
import CssBaseline from "@mui/material/CssBaseline";
import { ThemeProvider } from "@mui/material/styles";
import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, rs } from "@rstest/core";
import Decimal from "decimal.js-light";
import type { AppDataContext } from "@/App";
import OverviewPage, {
  formatUsdClean,
  usageSeriesValue,
} from "@/components/OverviewPage";
import { initializeI18n } from "@/lib/i18n";
import type { StatsOverviewResponse, StatsSeriesPoint } from "@/lib/types";
import { theme } from "@/theme";

function renderWithTheme(children: ReactNode) {
  return render(
    <StrictMode>
      <ThemeProvider theme={theme}>
        <CssBaseline />
        {children}
      </ThemeProvider>
    </StrictMode>,
  );
}

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

const TEST_SETTINGS = {
  apiBase: "http://127.0.0.1:8080",
  adminToken: "test-token",
};

function makeAppData(refreshKey = 0): AppDataContext {
  return {
    settings: TEST_SETTINGS,
    providers: [],
    providersLoaded: true,
    providerGroups: [],
    apiKeys: [],
    systemConfig: null,
    runtimeSettings: null,
    runtimeEnvPreview: null,
    status: "ready",
    linkOk: true,
    message: "",
    refreshKey,
    loadProviders: async () => undefined,
    updateProviderEnabled: async () => undefined,
    loadApiKeys: async () => undefined,
    loadSettings: async () => undefined,
    onApiBaseChange: () => undefined,
    onAdminTokenChange: () => undefined,
    onRefresh: async () => undefined,
    onLogout: () => undefined,
    onMessage: () => undefined,
  };
}

function makeOverview(
  overrides: Partial<StatsOverviewResponse> = {},
): StatsOverviewResponse {
  return {
    period: "today",
    window: { from_ms: 0, to_ms: 3_600_000 },
    kpis: {
      requests: 0,
      failed: 0,
      error_rate: 0,
      p95_latency_ms: null,
      avg_latency_ms: 0,
    },
    service_health: {
      providers_enabled: 1,
      endpoints_enabled: 1,
      upstream_keys_enabled: 1,
      healthy: 1,
      warning: 0,
      error: 0,
    },
    token_usage: {
      total_tokens: 0,
      input_tokens: 0,
      output_tokens: 0,
      visible_output_tokens: 0,
      cache_read_input_tokens: 0,
      cache_creation_input_tokens: 0,
      reasoning_output_tokens: 0,
      usage_observed_requests: 0,
    },
    pricing: { versions: [], usage_groups: [] },
    breakdown: { by_model: [], by_provider: [] },
    ...overrides,
  };
}

describe("OverviewPage helpers and edge states", () => {
  const fetchRequest = rs.spyOn(globalThis, "fetch");
  const consoleError = rs.spyOn(console, "error");

  beforeEach(() => {
    window.localStorage.clear();
    window.localStorage.setItem("faro_locale", "en");
    initializeI18n();
    fetchRequest.mockReset();
    consoleError.mockReset();
    consoleError.mockImplementation(() => undefined);
  });

  afterEach(() => {
    cleanup();
    fetchRequest.mockReset();
    consoleError.mockReset();
  });

  it("maps unobserved non-empty buckets to null while preserving empty and measured zero buckets", () => {
    const emptyBucket: StatsSeriesPoint = {
      bucket_start_ms: 0,
      request_success: 0,
      request_failed: 0,
      input_tokens: 0,
      output_tokens: 0,
      cache_read_input_tokens: 0,
      cache_creation_input_tokens: 0,
      usage_observed_requests: 0,
    };
    const unobservedBucket: StatsSeriesPoint = {
      ...emptyBucket,
      request_success: 2,
      usage_observed_requests: 0,
    };
    const observedZeroBucket: StatsSeriesPoint = {
      ...emptyBucket,
      request_success: 1,
      usage_observed_requests: 1,
    };
    const observedPositiveBucket: StatsSeriesPoint = {
      ...emptyBucket,
      request_success: 1,
      cache_creation_input_tokens: 420,
      usage_observed_requests: 1,
    };

    expect(usageSeriesValue(emptyBucket, 0)).toBe(0);
    expect(usageSeriesValue(unobservedBucket, 0)).toBeNull();
    expect(usageSeriesValue(observedZeroBucket, 0)).toBe(0);
    expect(usageSeriesValue(observedPositiveBucket, 420)).toBe(420);
  });

  it("preserves measured $0.00 cost when free priced requests coexist with unpriced requests", () => {
    expect(formatUsdClean(new Decimal(0), 2, 1)).toBe("$0.00*");
    expect(formatUsdClean(new Decimal(0), 2, 0)).toBe("$0.00");
    expect(formatUsdClean(new Decimal(0), 0, 2)).toBe("Unpriced");
    expect(formatUsdClean(new Decimal("0.004"), 1, 1)).toBe("< $0.01*");
  });

  it("shows stale-data alert with retry when a same-period refresh fails", async () => {
    let shouldFail = false;
    fetchRequest.mockImplementation(async () => {
      if (!shouldFail) {
        return jsonResponse(
          makeOverview({
            kpis: {
              requests: 42,
              failed: 0,
              error_rate: 0,
              p95_latency_ms: 100,
              avg_latency_ms: 50,
            },
          }),
        );
      }
      return jsonResponse({ error: "temporary outage" }, 503);
    });

    const rendered = renderWithTheme(<OverviewPage data={makeAppData(0)} />);
    expect(await screen.findByText("42")).toBeTruthy();

    shouldFail = true;
    rendered.rerender(
      <StrictMode>
        <ThemeProvider theme={theme}>
          <CssBaseline />
          <OverviewPage data={makeAppData(1)} />
        </ThemeProvider>
      </StrictMode>,
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("temporary outage");
    expect(alert.textContent).toContain(
      "Showing the last successfully retrieved data.",
    );
    expect(screen.getByText("42")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(consoleError).not.toHaveBeenCalled();
  });

  it("renders cache write legend, missing cache hit rate for zero prompt tokens, zero-cost priced rows, and empty breakdown copy", async () => {
    const freeCard = {
      schema_version: 2 as const,
      unit: "usd_per_million_tokens" as const,
      base: { input: "0", output: "0", cache_read: "0", cache_write: "0" },
      tiers: [],
    };
    const withRequestsAndEmptyBreakdown = makeOverview({
      kpis: {
        requests: 3,
        failed: 0,
        error_rate: 0,
        p95_latency_ms: 20,
        avg_latency_ms: 15,
      },
      token_usage: {
        total_tokens: 100,
        input_tokens: 0,
        output_tokens: 100,
        visible_output_tokens: 100,
        cache_read_input_tokens: 0,
        cache_creation_input_tokens: 0,
        reasoning_output_tokens: 0,
        usage_observed_requests: 3,
      },
      pricing: {
        versions: [{ id: 1, card: freeCard }],
        usage_groups: [
          {
            price_version_id: 1,
            tier_index: 0,
            request_count: 2,
            input_tokens: 0,
            output_tokens: 80,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
          },
          {
            price_version_id: null,
            tier_index: null,
            request_count: 1,
            input_tokens: 0,
            output_tokens: 20,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
          },
        ],
      },
      series: {
        interval_ms: 3_600_000,
        points: [
          {
            bucket_start_ms: 0,
            request_success: 1,
            request_failed: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 50,
            usage_observed_requests: 1,
          },
          {
            bucket_start_ms: 3_600_000,
            request_success: 1,
            request_failed: 0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            usage_observed_requests: 0,
          },
        ],
      },
      breakdown: { by_model: [], by_provider: [] },
    });

    fetchRequest.mockImplementation(async () =>
      jsonResponse(withRequestsAndEmptyBreakdown),
    );

    renderWithTheme(<OverviewPage data={makeAppData(0)} />);
    expect(await screen.findByText("$0.00*")).toBeTruthy();
    expect(screen.getByText("Cache Write")).toBeTruthy();
    expect(screen.queryByText("0.0%")).toBeNull();
    expect(screen.getByText("No usage breakdown")).toBeTruthy();
    expect(screen.queryByText("No requests in this period")).toBeNull();

    // Switching to a period with zero requests shows the no-requests message.
    fetchRequest.mockImplementation(async () =>
      jsonResponse(makeOverview({ period: "week" })),
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Last 7 days" }));
    });
    await waitFor(() =>
      expect(screen.getByText("No requests in this period")).toBeTruthy(),
    );
    expect(consoleError).not.toHaveBeenCalled();
  });

  it("exposes anomaly log drill-down links from the requests KPI and breakdown rows", async () => {
    fetchRequest.mockImplementation(async () =>
      jsonResponse(
        makeOverview({
          window: { from_ms: 1_735_603_200_000, to_ms: 1_735_689_599_999 },
          kpis: {
            requests: 895,
            failed: 10,
            error_rate: 10 / 895,
            p95_latency_ms: 210,
            avg_latency_ms: 95,
          },
          breakdown: {
            by_model: [],
            by_provider: [],
            by_api_key: [
              {
                api_key_id: 3,
                api_key_name: "Workstation Key",
                requests: 120,
                failed: 6,
                success_rate: 95,
                avg_latency_ms: 110,
                cache_hit_rate: 40,
                input_tokens: 1000,
                output_tokens: 500,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                total_tokens: 1500,
                cost_usd: "0.12",
                priced_requests: 120,
                unpriced_requests: 0,
                usage_observed_requests: 120,
              },
            ],
          },
        }),
      ),
    );

    renderWithTheme(<OverviewPage data={makeAppData(0)} />);
    const kpiFailedLink = await screen.findByRole("link", {
      name: "10 failed",
    });
    expect(kpiFailedLink.getAttribute("href")).toBe(
      "/logs?status_filter=anomaly&time_from_ms=1735603200000&time_to_ms=1735689599999",
    );

    fireEvent.click(screen.getByRole("button", { name: "By API Key" }));
    const keyFailedLink = await screen.findByRole("link", {
      name: "6 failed",
    });
    expect(keyFailedLink.getAttribute("href")).toBe(
      "/logs?api_key_id=3&time_from_ms=1735603200000&time_to_ms=1735689599999&status_filter=anomaly",
    );
    expect(consoleError).not.toHaveBeenCalled();
  });
});
