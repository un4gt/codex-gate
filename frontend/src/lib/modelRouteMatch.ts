import type { ModelRoutePolicy, ModelRouteTarget } from "./types";

export function sortRouteTargets(
  targets: ModelRouteTarget[],
): ModelRouteTarget[] {
  return [...targets]
    .map((target, index) => ({ target, index }))
    .sort((left, right) =>
      left.target.priority !== right.target.priority
        ? left.target.priority - right.target.priority
        : left.index - right.index,
    )
    .map(({ target }) => target);
}

export function isWildcardModelName(name: string): boolean {
  const trimmed = name.trim();
  return trimmed !== "*" && trimmed.includes("*");
}

export function isValidWildcardModelName(name: string): boolean {
  const trimmed = name.trim();
  if (!trimmed || trimmed === "*") return false;
  if (!trimmed.includes("*")) return true;
  for (const ch of trimmed) {
    if (ch !== "*") return true;
  }
  return false;
}

export function modelPatternMatches(pattern: string, model: string): boolean {
  const p = Array.from(pattern);
  const m = Array.from(model);
  let pi = 0;
  let mi = 0;
  let starIdx: number | null = null;
  let matchIdx = 0;

  while (mi < m.length) {
    if (pi < p.length && p[pi] === m[mi]) {
      pi += 1;
      mi += 1;
    } else if (pi < p.length && p[pi] === "*") {
      starIdx = pi;
      matchIdx = mi;
      pi += 1;
    } else if (starIdx !== null) {
      pi = starIdx + 1;
      matchIdx += 1;
      mi = matchIdx;
    } else {
      return false;
    }
  }
  while (pi < p.length && p[pi] === "*") {
    pi += 1;
  }
  return pi === p.length;
}

function comparePatternSpecificity(
  left: ModelRoutePolicy,
  right: ModelRoutePolicy,
): number {
  const leftChars = Array.from(left.model_name);
  const rightChars = Array.from(right.model_name);

  const leftLiterals = leftChars.filter((ch) => ch !== "*").length;
  const rightLiterals = rightChars.filter((ch) => ch !== "*").length;
  if (leftLiterals !== rightLiterals) return leftLiterals - rightLiterals;

  const leftPrefix = left.model_name.indexOf("*");
  const rightPrefix = right.model_name.indexOf("*");
  const effLeftPrefix = leftPrefix === -1 ? left.model_name.length : leftPrefix;
  const effRightPrefix =
    rightPrefix === -1 ? right.model_name.length : rightPrefix;
  if (effLeftPrefix !== effRightPrefix) return effLeftPrefix - effRightPrefix;

  const leftWildcards = leftChars.filter((ch) => ch === "*").length;
  const rightWildcards = rightChars.filter((ch) => ch === "*").length;
  if (leftWildcards !== rightWildcards) return rightWildcards - leftWildcards;

  if (left.model_name === right.model_name) return 0;
  return left.model_name < right.model_name ? 1 : -1;
}

export function effectiveTargetModel(
  target: Pick<ModelRouteTarget, "upstream_model">,
  fallbackModelName: string,
): string {
  const trimmed = target.upstream_model?.trim() ?? "";
  return trimmed || fallbackModelName;
}

export function distinctUpstreamModelsForTargets(
  targets: Array<Pick<ModelRouteTarget, "upstream_model" | "enabled">>,
  fallbackModelName: string,
  includeDisabled = false,
): string[] {
  const seen = new Set<string>();
  const ordered: string[] = [];
  for (const target of targets) {
    if (!includeDisabled && target.enabled === false) continue;
    const model = effectiveTargetModel(target, fallbackModelName);
    if (!model || seen.has(model)) continue;
    seen.add(model);
    ordered.push(model);
  }
  return ordered;
}

export function policyHasDistinctUpstreamModels(
  policy: ModelRoutePolicy,
): boolean {
  return (
    distinctUpstreamModelsForTargets(policy.targets, policy.model_name)
      .length >= 2
  );
}

export interface RoutePreviewTarget {
  target: ModelRouteTarget;
  upstreamModel: string;
}

export interface ModelRoutePreview {
  requestedModel: string;
  matchKind: "exact" | "wildcard" | "default";
  policy: ModelRoutePolicy;
  ruleEnabled: boolean;
  activeTargets: RoutePreviewTarget[];
  standbyTargets: RoutePreviewTarget[];
  hasDistinctModels: boolean;
  modelFallbackEnabled: boolean;
}

export function previewModelRoute(
  requestedModel: string,
  customPolicies: ModelRoutePolicy[],
  defaultPolicy: ModelRoutePolicy,
): ModelRoutePreview | null {
  const trimmed = requestedModel.trim();
  if (!trimmed) return null;

  let matchKind: "exact" | "wildcard" | "default" = "default";
  let matched: ModelRoutePolicy = defaultPolicy;

  const exact = customPolicies.find((policy) => policy.model_name === trimmed);
  if (exact) {
    matched = exact;
    matchKind = "exact";
  } else {
    let bestWildcard: ModelRoutePolicy | null = null;
    for (const policy of customPolicies) {
      if (
        policy.enabled === false ||
        !isWildcardModelName(policy.model_name) ||
        !modelPatternMatches(policy.model_name, trimmed)
      ) {
        continue;
      }
      if (
        !bestWildcard ||
        comparePatternSpecificity(policy, bestWildcard) > 0
      ) {
        bestWildcard = policy;
      }
    }
    if (bestWildcard) {
      matched = bestWildcard;
      matchKind = "wildcard";
    }
  }

  const ruleEnabled = matched.enabled !== false;
  const enabledTargets = sortRouteTargets(matched.targets)
    .filter((target) => target.enabled !== false)
    .map((target) => ({
      target,
      upstreamModel: effectiveTargetModel(target, trimmed),
    }));

  const distinctModels = new Set(
    enabledTargets.map((item) => item.upstreamModel),
  );
  const hasDistinctModels = distinctModels.size >= 2;
  const modelFallbackEnabled = Boolean(matched.model_fallback);

  if (
    matched.mode === "ordered" &&
    !modelFallbackEnabled &&
    enabledTargets.length > 0
  ) {
    const primaryModel = enabledTargets[0].upstreamModel;
    const activeTargets = enabledTargets.filter(
      (item) => item.upstreamModel === primaryModel,
    );
    const standbyTargets = enabledTargets.filter(
      (item) => item.upstreamModel !== primaryModel,
    );
    return {
      requestedModel: trimmed,
      matchKind,
      policy: matched,
      ruleEnabled,
      activeTargets,
      standbyTargets,
      hasDistinctModels,
      modelFallbackEnabled,
    };
  }

  return {
    requestedModel: trimmed,
    matchKind,
    policy: matched,
    ruleEnabled,
    activeTargets: enabledTargets,
    standbyTargets: [],
    hasDistinctModels,
    modelFallbackEnabled,
  };
}
