import { describe, expect, it } from "@rstest/core";

import {
  isValidWildcardModelName,
  modelPatternMatches,
  policyHasDistinctUpstreamModels,
  previewModelRoute,
} from "./modelRouteMatch";
import type { ModelRoutePolicy } from "./types";

const defaultPolicy: ModelRoutePolicy = {
  model_name: "*",
  enabled: true,
  mode: "ordered",
  sticky: true,
  failover: true,
  targets: [{ provider_id: 1, enabled: true, priority: 10, weight: 1 }],
};

describe("modelRouteMatch", () => {
  it("validates wildcard patterns and matches glob expressions", () => {
    expect(isValidWildcardModelName("gpt-5*")).toBe(true);
    expect(isValidWildcardModelName("claude-*-sonnet")).toBe(true);
    expect(isValidWildcardModelName("*")).toBe(false);
    expect(isValidWildcardModelName("**")).toBe(false);

    expect(modelPatternMatches("gpt-5*", "gpt-5")).toBe(true);
    expect(modelPatternMatches("gpt-5*", "gpt-5.4-preview")).toBe(true);
    expect(modelPatternMatches("gpt-5*", "gpt-4o")).toBe(false);
    expect(modelPatternMatches("claude-*-sonnet", "claude-3-7-sonnet")).toBe(
      true,
    );
    expect(modelPatternMatches("claude-*-sonnet", "claude-3-7-opus")).toBe(
      false,
    );
  });

  it("resolves exact over most-specific enabled wildcard over default", () => {
    const policies: ModelRoutePolicy[] = [
      {
        model_name: "gpt-*",
        enabled: true,
        mode: "ordered",
        sticky: true,
        failover: true,
        targets: [{ provider_id: 2, enabled: true, priority: 10, weight: 1 }],
      },
      {
        model_name: "gpt-5*",
        enabled: true,
        mode: "ordered",
        sticky: true,
        failover: true,
        targets: [{ provider_id: 3, enabled: true, priority: 10, weight: 1 }],
      },
      {
        model_name: "gpt-5.4-*",
        enabled: false,
        mode: "ordered",
        sticky: true,
        failover: true,
        targets: [{ provider_id: 4, enabled: true, priority: 10, weight: 1 }],
      },
      {
        model_name: "gpt-5.4",
        enabled: true,
        mode: "ordered",
        sticky: true,
        failover: true,
        targets: [
          {
            provider_id: 5,
            upstream_model: "gpt-5.4-exact",
            enabled: true,
            priority: 10,
            weight: 1,
          },
        ],
      },
    ];

    const exact = previewModelRoute("gpt-5.4", policies, defaultPolicy);
    expect(exact?.matchKind).toBe("exact");
    expect(exact?.activeTargets[0].target.provider_id).toBe(5);
    expect(exact?.activeTargets[0].upstreamModel).toBe("gpt-5.4-exact");

    const wildcard = previewModelRoute("gpt-5.4-mini", policies, defaultPolicy);
    expect(wildcard?.matchKind).toBe("wildcard");
    expect(wildcard?.policy.model_name).toBe("gpt-5*");
    expect(wildcard?.activeTargets[0].target.provider_id).toBe(3);
    expect(wildcard?.activeTargets[0].upstreamModel).toBe("gpt-5.4-mini");

    const fallback = previewModelRoute(
      "gemini-2.5-pro",
      policies,
      defaultPolicy,
    );
    expect(fallback?.matchKind).toBe("default");
    expect(fallback?.activeTargets[0].target.provider_id).toBe(1);
  });

  it("separates standby models when model_fallback is off and includes them when on", () => {
    const chainPolicy: ModelRoutePolicy = {
      model_name: "gpt-main",
      enabled: true,
      mode: "ordered",
      sticky: true,
      failover: true,
      model_fallback: false,
      targets: [
        {
          provider_id: 7,
          upstream_model: "gpt-5.4",
          enabled: true,
          priority: 10,
          weight: 1,
        },
        {
          provider_id: 7,
          upstream_model: "gpt-5.3",
          enabled: true,
          priority: 20,
          weight: 1,
        },
      ],
    };

    expect(policyHasDistinctUpstreamModels(chainPolicy)).toBe(true);

    const previewOff = previewModelRoute(
      "gpt-main",
      [chainPolicy],
      defaultPolicy,
    );
    expect(previewOff?.modelFallbackEnabled).toBe(false);
    expect(previewOff?.activeTargets.map((item) => item.upstreamModel)).toEqual(
      ["gpt-5.4"],
    );
    expect(
      previewOff?.standbyTargets.map((item) => item.upstreamModel),
    ).toEqual(["gpt-5.3"]);

    const previewOn = previewModelRoute(
      "gpt-main",
      [{ ...chainPolicy, model_fallback: true }],
      defaultPolicy,
    );
    expect(previewOn?.modelFallbackEnabled).toBe(true);
    expect(previewOn?.activeTargets.map((item) => item.upstreamModel)).toEqual([
      "gpt-5.4",
      "gpt-5.3",
    ]);
    expect(previewOn?.standbyTargets).toEqual([]);
  });
});
