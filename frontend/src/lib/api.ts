import type {
  ApiKeySummary,
  ApiKeyWorkspace,
  ConnectionSettings,
  ConsolePreferencesPatch,
  ConsolePreferences,
  CodexOAuthAccount,
  CodexClientVersionStatus,
  CodexOAuthFlow,
  CodexOAuthSession,
  CreateApiKeyInput,
  CreateEndpointInput,
  CreatePriceInput,
  CreateProviderInput,
  BatchCreateProviderKeysInput,
  BatchCreateProviderKeysResult,
  CreateProviderKeyInput,
  CreatedApiKey,
  GatewayModelPolicy,
  ModelAlias,
  ModelAliasTarget,
  ModelPrice,
  NotificationChannel,
  NotificationChannelCreateResponse,
  NotificationChannelInput,
  NotificationChannelUpdateInput,
  NotificationDelivery,
  NotificationDeliveryDetail,
  NotificationDeliveryList,
  NotificationLocale,
  NotificationRule,
  NotificationRuleInput,
  NotificationRuleUpdateInput,
  NotificationSchedulePreview,
  NotificationSummary,
  ProviderModel,
  ProviderModelInventory,
  ProviderGroup,
  ProviderSummary,
  ProviderWorkspace,
  RequestLogRow,
  RequestLogSearchParams,
  RequestOverrides,
  RuntimeEnvPreviewResponse,
  RuntimeSettingsResponse,
  StatsPeriod,
  StatsDailyRow,
  StatsLiveResponse,
  StatsOverviewResponse,
  StatsReceipt,
  SystemConfigResponse,
  UpdateApiKeyInput,
  UpdateEndpointInput,
  UpdateProviderInput,
  UpdateProviderKeyInput,
  UpstreamEndpointSummary,
  UpstreamKeyMeta,
  UpstreamKeyModel,
  UpstreamKeyTestResult,
  UpstreamModelTestInput,
  UpstreamModelTestResult,
} from './types';

export class ApiRequestError extends Error {
  readonly path: string;
  readonly status: number;

  constructor(path: string, status: number, details: string) {
    super(`${path} 请求失败：${status}${details ? ` ${details}` : ''}`);
    this.name = 'ApiRequestError';
    this.path = path;
    this.status = status;
  }
}

type AuthenticationFailure = ConnectionSettings & { path: string };
const authenticationListeners = new Set<(failure: AuthenticationFailure) => void>();

export function subscribeAuthenticationFailures(listener: (failure: AuthenticationFailure) => void) {
  authenticationListeners.add(listener);
  return () => { authenticationListeners.delete(listener); };
}

function normalizeBase(apiBase: string): string {
  return apiBase.trim().replace(/\/$/, '');
}

function requireConnection(settings: ConnectionSettings) {
  const apiBase = normalizeBase(settings.apiBase);
  const adminToken = settings.adminToken.trim();

  if (!apiBase) {
    throw new Error('服务地址不能为空');
  }
  if (!adminToken) {
    throw new Error('管理员口令不能为空');
  }

  return { apiBase, adminToken };
}

async function requestJson<T>(apiBase: string, path: string, adminToken: string, init?: RequestInit): Promise<T> {
  const response = await fetch(`${normalizeBase(apiBase)}${path}`, {
    ...init,
    headers: {
      Authorization: `Bearer ${adminToken}`,
      ...(init?.body ? { 'Content-Type': 'application/json' } : {}),
      ...(init?.headers ?? {}),
    },
  });

  if (!response.ok) {
    const body = await response.text();
    if (
      (response.status === 401 || response.status === 403)
      && response.headers.get('x-faro-upstream-error') !== '1'
      && response.headers.get('x-little-gate-upstream-error') !== '1'
    ) {
      for (const listener of authenticationListeners) listener({ apiBase: normalizeBase(apiBase), adminToken, path });
    }
    throw new ApiRequestError(path, response.status, body || response.statusText);
  }

  if (response.status === 204) {
    return undefined as T;
  }

  const contentType = response.headers.get('content-type')?.toLowerCase() ?? '';
  if (!contentType.includes('application/json')) {
    const body = await response.text();
    const looksLikeHtml = body.trimStart().startsWith('<');
    throw new Error(looksLikeHtml ? '服务地址返回的不是后台数据，请确认服务地址。' : '服务返回格式不正确。');
  }

  try {
    return (await response.json()) as T;
  } catch {
    throw new Error('服务返回格式不正确。');
  }
}

async function fetchJson<T>(apiBase: string, path: string, adminToken: string): Promise<T> {
  return requestJson<T>(apiBase, path, adminToken);
}

async function postJson<T>(apiBase: string, path: string, adminToken: string, body: unknown): Promise<T> {
  return requestJson<T>(apiBase, path, adminToken, {
    method: 'POST',
    body: JSON.stringify(body),
  });
}

async function patchJson<T>(apiBase: string, path: string, adminToken: string, body: unknown): Promise<T> {
  return requestJson<T>(apiBase, path, adminToken, {
    method: 'PATCH',
    body: JSON.stringify(body),
  });
}

async function deleteJson<T>(apiBase: string, path: string, adminToken: string): Promise<T> {
  return requestJson<T>(apiBase, path, adminToken, {
    method: 'DELETE',
  });
}

export async function loadPrices(settings: ConnectionSettings): Promise<ModelPrice[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ModelPrice[]>(apiBase, '/api/v1/prices', adminToken);
}

export async function loadNotificationSummary(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<NotificationSummary>(apiBase, '/api/v1/notifications/summary', adminToken);
}

export async function loadNotificationChannels(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  const response = await fetchJson<{ items: NotificationChannel[] }>(
    apiBase,
    '/api/v1/notifications/channels',
    adminToken,
  );
  return response.items;
}

export async function createNotificationChannel(
  settings: ConnectionSettings,
  payload: NotificationChannelInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<NotificationChannelCreateResponse>(
    apiBase,
    '/api/v1/notifications/channels',
    adminToken,
    payload,
  );
}

export async function updateNotificationChannel(
  settings: ConnectionSettings,
  id: number,
  payload: NotificationChannelUpdateInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<NotificationChannel>(
    apiBase,
    `/api/v1/notifications/channels/${id}`,
    adminToken,
    payload,
  );
}

export async function deleteNotificationChannel(settings: ConnectionSettings, id: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/notifications/channels/${id}`, adminToken);
}

export async function testNotificationChannel(
  settings: ConnectionSettings,
  id: number,
  locale: NotificationLocale,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ run_id: string }>(
    apiBase,
    `/api/v1/notifications/channels/${id}/test`,
    adminToken,
    { locale },
  );
}

export async function loadNotificationRules(
  settings: ConnectionSettings,
  kind?: 'scheduled_report' | 'threshold_alert',
) {
  const { apiBase, adminToken } = requireConnection(settings);
  const suffix = kind ? `?kind=${kind}` : '';
  const response = await fetchJson<{ items: NotificationRule[] }>(
    apiBase,
    `/api/v1/notifications/rules${suffix}`,
    adminToken,
  );
  return response.items;
}

export async function createNotificationRule(
  settings: ConnectionSettings,
  payload: NotificationRuleInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<NotificationRule>(
    apiBase,
    '/api/v1/notifications/rules',
    adminToken,
    payload,
  );
}

export async function updateNotificationRule(
  settings: ConnectionSettings,
  id: number,
  payload: NotificationRuleUpdateInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<NotificationRule>(
    apiBase,
    `/api/v1/notifications/rules/${id}`,
    adminToken,
    payload,
  );
}

export async function deleteNotificationRule(settings: ConnectionSettings, id: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/notifications/rules/${id}`, adminToken);
}

export async function runNotificationRule(settings: ConnectionSettings, id: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ run_id: string }>(
    apiBase,
    `/api/v1/notifications/rules/${id}/run`,
    adminToken,
    {},
  );
}

export async function previewNotificationSchedule(
  settings: ConnectionSettings,
  cron: string,
  timezone: string,
  content: "overview" | "daily_receipt" = "overview",
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<NotificationSchedulePreview>(
    apiBase,
    '/api/v1/notifications/schedule-preview',
    adminToken,
    { cron, timezone, ...(content === "daily_receipt" ? { content } : {}) },
  );
}

export async function loadNotificationDeliveries(
  settings: ConnectionSettings,
  options: { offset?: number; limit?: number; status?: string; ruleId?: number } = {},
) {
  const { apiBase, adminToken } = requireConnection(settings);
  const search = new URLSearchParams();
  search.set('offset', String(options.offset ?? 0));
  search.set('limit', String(options.limit ?? 50));
  if (options.status) search.set('status', options.status);
  if (typeof options.ruleId === 'number') search.set('rule_id', String(options.ruleId));
  return fetchJson<NotificationDeliveryList>(
    apiBase,
    `/api/v1/notifications/deliveries?${search.toString()}`,
    adminToken,
  );
}

export async function retryNotificationDelivery(settings: ConnectionSettings, id: string) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<NotificationDelivery>(
    apiBase,
    `/api/v1/notifications/deliveries/${encodeURIComponent(id)}/retry`,
    adminToken,
    {},
  );
}

export async function loadNotificationDelivery(settings: ConnectionSettings, id: string) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<NotificationDeliveryDetail>(
    apiBase,
    `/api/v1/notifications/deliveries/${encodeURIComponent(id)}`,
    adminToken,
  );
}

export async function loadSystemConfig(settings: ConnectionSettings): Promise<SystemConfigResponse> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<SystemConfigResponse>(apiBase, '/api/v1/system/config', adminToken);
}

export async function loadRuntimeSettings(settings: ConnectionSettings): Promise<RuntimeSettingsResponse> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<RuntimeSettingsResponse>(apiBase, '/api/v1/runtime-settings', adminToken);
}

export async function updateRuntimeSetting(settings: ConnectionSettings, key: string, value: string | number | boolean | null) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, '/api/v1/runtime-settings', adminToken, { key, value });
}

export async function updateCodexClientVersion(
  settings: ConnectionSettings,
  input: { auto_sync?: boolean; manual_version?: string | null },
): Promise<CodexClientVersionStatus> {
  const { apiBase, adminToken } = requireConnection(settings);
  return requestJson<CodexClientVersionStatus>(apiBase, '/api/v1/codex-version', adminToken, {
    method: 'PUT',
    body: JSON.stringify(input),
  });
}

export async function syncCodexClientVersion(
  settings: ConnectionSettings,
): Promise<CodexClientVersionStatus> {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<CodexClientVersionStatus>(apiBase, '/api/v1/codex-version/sync', adminToken, {});
}

export async function previewRuntimeEnv(settings: ConnectionSettings): Promise<RuntimeEnvPreviewResponse> {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<RuntimeEnvPreviewResponse>(apiBase, '/api/v1/runtime-settings/env-preview', adminToken, {});
}

export async function loadStatsDaily(settings: ConnectionSettings, days: number): Promise<StatsDailyRow[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  const safeDays = Math.max(1, Math.min(Math.trunc(days), 2000));
  return fetchJson<StatsDailyRow[]>(apiBase, `/api/v1/stats/daily?days=${safeDays}`, adminToken);
}

export async function loadStatsReceipt(settings: ConnectionSettings, from: string, to: string, lang: string) {
  const { apiBase, adminToken } = requireConnection(settings);
  const query = new URLSearchParams({ from, to, lang, format: "preview" });
  return fetchJson<{ receipt: StatsReceipt; pages: string[] }>(apiBase, `/api/v1/stats/receipt?${query}`, adminToken);
}

export async function loadRequestLogs(settings: ConnectionSettings, params: RequestLogSearchParams): Promise<RequestLogRow[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  const search = new URLSearchParams();
  search.set('page', String(params.page));
  search.set('page_size', String(params.page_size));
  if (params.query?.trim()) {
    search.set('query', params.query.trim());
  }
  if (params.model?.trim()) {
    search.set('model', params.model.trim());
  }
  if (typeof params.provider_id === 'number') {
    search.set('provider_id', String(params.provider_id));
  }
  if (typeof params.endpoint_id === 'number') {
    search.set('endpoint_id', String(params.endpoint_id));
  }
  if (typeof params.upstream_key_id === 'number') {
    search.set('upstream_key_id', String(params.upstream_key_id));
  }
  if (typeof params.api_key_id === 'number') {
    search.set('api_key_id', String(params.api_key_id));
  }
  if (typeof params.api_key_log_enabled === 'boolean') {
    search.set('api_key_log_enabled', String(params.api_key_log_enabled));
  }
  if (params.api_format) {
    search.set('api_format', params.api_format);
  }
  if (params.error_type?.trim()) {
    search.set('error_type', params.error_type.trim());
  }
  if (typeof params.status_class === 'number') {
    search.set('status_class', String(params.status_class));
  }
  if (params.status_filter) {
    search.set('status_filter', params.status_filter);
  }
  if (typeof params.time_from_ms === 'number') {
    search.set('time_from_ms', String(params.time_from_ms));
  }
  if (typeof params.time_to_ms === 'number') {
    search.set('time_to_ms', String(params.time_to_ms));
  }
  if (typeof params.duration_ms_min === 'number') {
    search.set('duration_ms_min', String(params.duration_ms_min));
  }
  if (typeof params.duration_ms_max === 'number') {
    search.set('duration_ms_max', String(params.duration_ms_max));
  }
  if (typeof params.total_tokens_min === 'number') {
    search.set('total_tokens_min', String(params.total_tokens_min));
  }
  if (typeof params.total_tokens_max === 'number') {
    search.set('total_tokens_max', String(params.total_tokens_max));
  }
  if (typeof params.usage_observed === 'boolean') {
    search.set('usage_observed', String(params.usage_observed));
  }
  if (typeof params.reasoning_output_tokens_min === 'number') {
    search.set('reasoning_output_tokens_min', String(params.reasoning_output_tokens_min));
  }
  if (typeof params.reasoning_output_tokens_max === 'number') {
    search.set('reasoning_output_tokens_max', String(params.reasoning_output_tokens_max));
  }
  if (typeof params.cache_read_input_tokens_min === 'number') {
    search.set('cache_read_input_tokens_min', String(params.cache_read_input_tokens_min));
  }
  if (typeof params.cache_read_input_tokens_max === 'number') {
    search.set('cache_read_input_tokens_max', String(params.cache_read_input_tokens_max));
  }
  if (typeof params.cache_creation_input_tokens_min === 'number') {
    search.set('cache_creation_input_tokens_min', String(params.cache_creation_input_tokens_min));
  }
  if (typeof params.cache_creation_input_tokens_max === 'number') {
    search.set('cache_creation_input_tokens_max', String(params.cache_creation_input_tokens_max));
  }
  return fetchJson<RequestLogRow[]>(apiBase, `/api/v1/logs?${search.toString()}`, adminToken);
}

export interface LogEndpoint {
  id: number;
  provider_id: number;
  name: string;
  provider_name: string;
}

export async function loadLogEndpoints(settings: ConnectionSettings): Promise<LogEndpoint[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<LogEndpoint[]>(apiBase, '/api/v1/logs/endpoints', adminToken);
}

export async function loadStatsOverview(
  settings: ConnectionSettings,
  period: StatsPeriod = 'today',
  customRange?: { startDate?: string; endDate?: string },
): Promise<StatsOverviewResponse> {
  const { apiBase, adminToken } = requireConnection(settings);
  const search = new URLSearchParams({ period });
  if (period === 'custom' && customRange?.startDate && customRange?.endDate) {
    search.set('start_date', customRange.startDate);
    search.set('end_date', customRange.endDate);
  }
  return fetchJson<StatsOverviewResponse>(apiBase, `/api/v1/stats/overview?${search.toString()}`, adminToken);
}

export async function loadStatsLive(
  settings: ConnectionSettings,
): Promise<StatsLiveResponse> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<StatsLiveResponse>(apiBase, '/api/v1/stats/live', adminToken);
}

export async function loadProviderWorkspace(settings: ConnectionSettings): Promise<ProviderWorkspace[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ProviderWorkspace[]>(apiBase, '/api/v1/upstreams', adminToken);
}

export async function loadProviderGroups(settings: ConnectionSettings): Promise<ProviderGroup[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ProviderGroup[]>(apiBase, '/api/v1/provider-groups', adminToken);
}

export async function createProviderGroup(settings: ConnectionSettings, name: string) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number }>(apiBase, '/api/v1/provider-groups', adminToken, { name });
}

export async function updateProviderGroup(settings: ConnectionSettings, groupId: number, name: string) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/provider-groups/${groupId}`, adminToken, { name });
}

export async function deleteProviderGroup(settings: ConnectionSettings, groupId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/provider-groups/${groupId}`, adminToken);
}

export async function loadModelAliases(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ModelAlias[]>(apiBase, '/api/v1/model-aliases', adminToken);
}

export async function createModelAlias(
  settings: ConnectionSettings,
  payload: { name: string; enabled: boolean; mode: 'ordered' | 'weighted' },
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number }>(apiBase, '/api/v1/model-aliases', adminToken, payload);
}

export async function updateModelAlias(
  settings: ConnectionSettings,
  aliasId: number,
  payload: { name?: string; enabled?: boolean; mode?: 'ordered' | 'weighted' },
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/model-aliases/${aliasId}`, adminToken, payload);
}

export async function deleteModelAlias(settings: ConnectionSettings, aliasId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/model-aliases/${aliasId}`, adminToken);
}

export async function createModelAliasTarget(
  settings: ConnectionSettings,
  aliasId: number,
  payload: { provider_id: number; upstream_model: string; enabled: boolean; priority: number; weight: number },
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number }>(apiBase, `/api/v1/model-aliases/${aliasId}/targets`, adminToken, payload);
}

export async function updateModelAliasTarget(
  settings: ConnectionSettings,
  targetId: number,
  payload: Partial<{ provider_id: number; upstream_model: string; enabled: boolean; priority: number; weight: number }>,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/model-alias-targets/${targetId}`, adminToken, payload);
}

export async function deleteModelAliasTarget(settings: ConnectionSettings, targetId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/model-alias-targets/${targetId}`, adminToken);
}

export async function loadApiKeyWorkspace(settings: ConnectionSettings): Promise<ApiKeyWorkspace[]> {
  const { apiBase, adminToken } = requireConnection(settings);
  const apiKeys = await fetchJson<ApiKeySummary[]>(apiBase, '/api/v1/api-keys', adminToken);

  return apiKeys.map((apiKey) => ({
    apiKey,
    totals: {
      requests: 0,
      success: 0,
      failed: 0,
      tokens: apiKey.lifetime_usage?.total_tokens ?? 0,
      averageWaitMs: 0,
      activeDays: 0,
    },
    recentModels: [],
  }));
}

export async function createProvider(settings: ConnectionSettings, payload: Pick<CreateProviderInput, 'name' | 'provider_type'> & Partial<Omit<CreateProviderInput,'name' | 'provider_type'>>) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number; endpoint_ids: number[]; key_ids: number[] }>(apiBase, '/api/v1/upstreams', adminToken, payload);
}

export async function updateProvider(settings: ConnectionSettings, providerId: number, payload: UpdateProviderInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/upstreams/${providerId}`, adminToken, payload);
}

export async function deleteProvider(settings: ConnectionSettings, providerId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/upstreams/${providerId}`, adminToken);
}

export async function resetProviderCircuit(settings: ConnectionSettings, providerId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ ok: boolean }>(
    apiBase,
    `/api/v1/upstreams/${providerId}/circuit/reset`,
    adminToken,
    {},
  );
}

export async function reorderProviderChildren(settings: ConnectionSettings, providerId: number, kind: 'endpoints' | 'keys', ids: number[]) {
  const { apiBase, adminToken } = requireConnection(settings);
  return requestJson<{ ok: boolean }>(apiBase, `/api/v1/upstreams/${providerId}/${kind}/order`, adminToken, {
    method: 'PUT', body: JSON.stringify({ ids }),
  });
}

export async function createEndpoint(settings: ConnectionSettings, providerId: number, payload: CreateEndpointInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number }>(apiBase, `/api/v1/upstreams/${providerId}/endpoints`, adminToken, payload);
}

export async function updateEndpoint(settings: ConnectionSettings, endpointId: number, payload: UpdateEndpointInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/endpoints/${endpointId}`, adminToken, payload);
}

export async function deleteEndpoint(settings: ConnectionSettings, endpointId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/endpoints/${endpointId}`, adminToken);
}

export async function createProviderKey(settings: ConnectionSettings, providerId: number, payload: CreateProviderKeyInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ id: number; name?: string }>(apiBase, `/api/v1/upstreams/${providerId}/keys`, adminToken, payload);
}

export async function batchCreateProviderKeys(
  settings: ConnectionSettings,
  providerId: number,
  payload: BatchCreateProviderKeysInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<BatchCreateProviderKeysResult>(
    apiBase,
    `/api/v1/upstreams/${providerId}/keys/batch`,
    adminToken,
    payload,
  );
}

export async function testProviderKey(
  settings: ConnectionSettings,
  keyId: number,
  endpointId?: number,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<UpstreamKeyTestResult>(
    apiBase,
    `/api/v1/keys/${keyId}/test`,
    adminToken,
    endpointId ? { endpoint_id: endpointId } : {},
  );
}

export async function testUpstreamModel(
  settings: ConnectionSettings,
  providerId: number,
  payload: UpstreamModelTestInput = {},
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<UpstreamModelTestResult>(
    apiBase,
    `/api/v1/upstreams/${providerId}/test`,
    adminToken,
    payload,
  );
}

export async function updateProviderKey(settings: ConnectionSettings, keyId: number, payload: UpdateProviderKeyInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/keys/${keyId}`, adminToken, payload);
}

export async function deleteProviderKey(settings: ConnectionSettings, keyId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/keys/${keyId}`, adminToken);
}

export async function startCodexOAuthSession(
  settings: ConnectionSettings,
  providerId: number,
  replaceKeyId: number | null,
  flow: CodexOAuthFlow = 'device',
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<CodexOAuthSession>(
    apiBase,
    `/api/v1/upstreams/${providerId}/codex-oauth/sessions`,
    adminToken,
    { replace_key_id: replaceKeyId, flow },
  );
}

export async function loadCodexOAuthSession(
  settings: ConnectionSettings,
  sessionId: string,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<CodexOAuthSession>(
    apiBase,
    `/api/v1/codex-oauth/sessions/${encodeURIComponent(sessionId)}`,
    adminToken,
  );
}

export async function cancelCodexOAuthSession(
  settings: ConnectionSettings,
  sessionId: string,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(
    apiBase,
    `/api/v1/codex-oauth/sessions/${encodeURIComponent(sessionId)}`,
    adminToken,
  );
}

export async function submitCodexOAuthCallback(
  settings: ConnectionSettings,
  sessionId: string,
  redirectUrl: string,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<CodexOAuthSession>(
    apiBase,
    `/api/v1/codex-oauth/sessions/${encodeURIComponent(sessionId)}/callback`,
    adminToken,
    { redirect_url: redirectUrl },
  );
}

export async function refreshCodexOAuthQuota(
  settings: ConnectionSettings,
  keyId: number,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<CodexOAuthAccount>(
    apiBase,
    `/api/v1/keys/${keyId}/codex-oauth/quota/refresh`,
    adminToken,
    {},
  );
}

export async function createPrice(settings: ConnectionSettings, payload: CreatePriceInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{
    id: number;
    backfilled_requests: number;
    history_recalculation_pending: boolean;
  }>(apiBase, '/api/v1/prices', adminToken, payload);
}

export async function updatePrice(
  settings: ConnectionSettings,
  priceId: number,
  priceData: CreatePriceInput['price_data'],
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{
    id: number;
    replaced_price_id: number;
    backfilled_requests: number;
    history_recalculation_pending: boolean;
  }>(apiBase, `/api/v1/prices/${priceId}`, adminToken, { price_data: priceData });
}

export async function deletePrice(settings: ConnectionSettings, priceId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<{
    ok: boolean;
    deactivated_price_id: number;
    provider_id: number | null;
    model_name: string;
    backfilled_requests: number;
    history_recalculation_pending: boolean;
  }>(apiBase, `/api/v1/prices/${priceId}`, adminToken);
}

export async function createApiKey(settings: ConnectionSettings, payload: CreateApiKeyInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<CreatedApiKey>(apiBase, '/api/v1/api-keys', adminToken, payload);
}

export async function updateApiKey(settings: ConnectionSettings, apiKeyId: number, payload: UpdateApiKeyInput) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/api-keys/${apiKeyId}`, adminToken, payload);
}

export async function deleteApiKey(settings: ConnectionSettings, apiKeyId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/api-keys/${apiKeyId}`, adminToken);
}

export async function testEndpointConnection(settings: ConnectionSettings, endpointId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ ok: boolean; status: number | null; url: string; message: string | null }>(
    apiBase,
    `/api/v1/endpoints/${endpointId}/test`,
    adminToken,
    {},
  );
}

export async function loadUpstreamKeyModels(settings: ConnectionSettings, upstreamKeyId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<UpstreamKeyModel[]>(apiBase, `/api/v1/keys/${upstreamKeyId}/models`, adminToken);
}

export async function syncUpstreamKeyModels(settings: ConnectionSettings, upstreamKeyId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<UpstreamKeyModel[]>(apiBase, `/api/v1/keys/${upstreamKeyId}/models/sync`, adminToken, {});
}

export async function addUpstreamKeyModels(settings: ConnectionSettings, upstreamKeyId: number, models: string[]) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<UpstreamKeyModel[]>(apiBase, `/api/v1/keys/${upstreamKeyId}/models`, adminToken, { models });
}

export async function updateUpstreamKeyModel(settings: ConnectionSettings, modelId: number, payload: { enabled: boolean }) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/key-models/${modelId}`, adminToken, payload);
}

export async function deleteUpstreamKeyModel(settings: ConnectionSettings, modelId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/key-models/${modelId}`, adminToken);
}

export async function loadProviderModels(settings: ConnectionSettings, providerId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ProviderModel[]>(apiBase, `/api/v1/upstreams/${providerId}/models`, adminToken);
}

export async function loadProviderModelInventory(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ProviderModelInventory[]>(apiBase, '/api/v1/provider-models', adminToken);
}

export interface PreviewDraftUpstreamModelsInput {
  provider_type: string;
  endpoints: string[];
  keys: string[];
  proxy_url?: string;
  request_overrides?: RequestOverrides;
}

export interface ExistingProviderModelsPreview {
  remote_models: string[];
  existing_models: ProviderModel[];
}

export async function previewDraftUpstreamModels(
  settings: ConnectionSettings,
  payload: PreviewDraftUpstreamModelsInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<{ models: string[] }>(
    apiBase,
    '/api/v1/upstreams/models/preview',
    adminToken,
    payload,
  );
}

export async function previewExistingProviderModels(
  settings: ConnectionSettings,
  providerId: number,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<ExistingProviderModelsPreview>(
    apiBase,
    `/api/v1/upstreams/${providerId}/models/preview`,
    adminToken,
    {},
  );
}

export async function syncProviderModels(
  settings: ConnectionSettings,
  providerId: number,
  payload: { selected_models?: string[]; remote_models?: string[] } = {},
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<ProviderModel[]>(
    apiBase,
    `/api/v1/upstreams/${providerId}/models/sync`,
    adminToken,
    payload,
  );
}

export async function addProviderModels(settings: ConnectionSettings, providerId: number, models: string[]) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<ProviderModel[]>(apiBase, `/api/v1/upstreams/${providerId}/models`, adminToken, { models });
}

export async function updateProviderModel(
  settings: ConnectionSettings,
  modelId: number,
  payload: {
    alias?: string | null;
    enabled?: boolean;
    responses_via_chat_enabled?: boolean;
    messages_via_chat_enabled?: boolean;
  },
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, `/api/v1/provider-models/${modelId}`, adminToken, payload);
}

export async function loadConsolePreferences(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<ConsolePreferences>(apiBase, '/api/v1/console-preferences', adminToken);
}

export async function updateConsolePreferences(
  settings: ConnectionSettings,
  patch: ConsolePreferencesPatch,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<ConsolePreferences>(apiBase, '/api/v1/console-preferences', adminToken, patch);
}

export async function deleteProviderModel(settings: ConnectionSettings, modelId: number) {
  const { apiBase, adminToken } = requireConnection(settings);
  return deleteJson<void>(apiBase, `/api/v1/provider-models/${modelId}`, adminToken);
}

export async function loadGatewayModelPolicies(settings: ConnectionSettings) {
  const { apiBase, adminToken } = requireConnection(settings);
  return fetchJson<GatewayModelPolicy[]>(apiBase, '/api/v1/gateway-models', adminToken);
}

export async function updateGatewayModelPolicy(
  settings: ConnectionSettings,
  payload: { model_name: string; enabled: boolean },
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return patchJson<{ ok: boolean }>(apiBase, '/api/v1/gateway-models', adminToken, payload);
}

export interface PriceSyncConfig { enabled: boolean; source_url: string; interval_minutes: number }
export interface PriceSyncJob {
  id: string; status: 'running' | 'preview' | 'applied' | 'failed'; source_version: string; error: string | null;
  counts: { added: number; updated: number; unchanged: number; manual_preserved: number; failed: number };
  conflicts: { model_name: string; local_id: number; local_price: ModelPrice['price_data']; cloud_price: ModelPrice['price_data'] }[];
}
export interface PriceSyncStatus { config: PriceSyncConfig; running: boolean; last_success_ms: number | null; next_run_ms: number | null; last_job?: PriceSyncJob }
export function loadPriceSync(settings: ConnectionSettings): Promise<PriceSyncStatus> {
  return requestJson(settings.apiBase, '/api/v1/price-sync', settings.adminToken);
}
export function savePriceSyncConfig(settings: ConnectionSettings, config: PriceSyncConfig): Promise<PriceSyncConfig> {
  return requestJson(settings.apiBase, '/api/v1/price-sync/config', settings.adminToken, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(config) });
}
export function previewPriceSync(settings: ConnectionSettings): Promise<{ id: string }> {
  return requestJson(settings.apiBase, '/api/v1/price-sync/preview', settings.adminToken, { method: 'POST' });
}
export function loadPriceSyncJob(settings: ConnectionSettings, id: string): Promise<PriceSyncJob> {
  return requestJson(settings.apiBase, `/api/v1/price-sync/jobs/${encodeURIComponent(id)}`, settings.adminToken);
}
export function applyPriceSync(settings: ConnectionSettings, job: PriceSyncJob, useCloud: string[]): Promise<PriceSyncJob> {
  return requestJson(settings.apiBase, `/api/v1/price-sync/apply/${encodeURIComponent(job.id)}`, settings.adminToken, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ source_version: job.source_version, use_cloud: useCloud }) });
}

export async function loadUpstreamConfig(settings: ConnectionSettings, id:number) {
  const {apiBase,adminToken}=requireConnection(settings);
  return fetchJson<ProviderWorkspace>(apiBase, `/api/v1/upstreams/${id}`, adminToken);
}
export async function loadUpstreamRuntime(settings: ConnectionSettings, id:number) {
  const {apiBase,adminToken}=requireConnection(settings);
  return fetchJson<import('./types').UpstreamRuntimeState>(apiBase, `/api/v1/upstreams/${id}/runtime`, adminToken);
}
export async function loadModelRoutePolicies(settings: ConnectionSettings) {
  const {apiBase,adminToken}=requireConnection(settings);
  return fetchJson<import('./types').ModelRoutePolicy[]>(apiBase, '/api/v1/model-route-policies', adminToken);
}
export async function saveModelRoutePolicy(
  settings: ConnectionSettings,
  policy: import('./types').SaveModelRoutePolicyInput,
) {
  const {apiBase,adminToken}=requireConnection(settings);
  return requestJson<import('./types').ModelRoutePolicy>(apiBase, '/api/v1/model-route-policies', adminToken,{method:'PUT',body:JSON.stringify(policy)});
}

export async function resetModelRoutePolicy(settings: ConnectionSettings, model_name: string) {
  const {apiBase,adminToken}=requireConnection(settings);
  return requestJson(apiBase, '/api/v1/model-route-policies', adminToken, {method:'DELETE',body:JSON.stringify({model_name})});
}

export async function approveCliAuth(
  settings: ConnectionSettings,
  payload: import('./types').ApproveCliAuthInput,
) {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<import('./types').ApproveCliAuthResponse>(
    apiBase,
    '/api/v1/cli-auth/approve',
    adminToken,
    payload,
  );
}

export async function exportConfigBackup(
  settings: ConnectionSettings,
  includeSecrets: boolean,
): Promise<import('./types').ConfigBackupDocument> {
  const { apiBase, adminToken } = requireConnection(settings);
  const query = includeSecrets ? '?include_secrets=true' : '?include_secrets=false';
  return fetchJson<import('./types').ConfigBackupDocument>(
    apiBase,
    `/api/v1/config/backup${query}`,
    adminToken,
  );
}

export async function restoreConfigBackup(
  settings: ConnectionSettings,
  backup: import('./types').ConfigBackupDocument,
  dryRun: boolean,
): Promise<import('./types').ConfigRestoreSummary> {
  const { apiBase, adminToken } = requireConnection(settings);
  return postJson<import('./types').ConfigRestoreSummary>(
    apiBase,
    '/api/v1/config/restore',
    adminToken,
    { dry_run: dryRun, backup },
  );
}
