use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pricing::PriceCard;
use crate::request_overrides::RequestOverrides;

#[derive(Clone, Debug)]
pub struct ApiKeyAuth {
    pub id: i64,
    pub created_at_ms: i64,
    pub usage_limit: Option<crate::api_key_usage::ApiKeyLimit>,
    pub policy_limits: crate::api_key_usage::ApiKeyPolicyLimits,
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
    pub log_enabled: bool,
    pub name: String,
    pub provider_groups: Vec<ProviderGroupRef>,
    pub allowed_provider_ids: Vec<i64>,
}

#[derive(Clone, Debug)]
pub struct UpstreamProvider {
    pub request_timeout_ms: Option<u64>,
    pub endpoint_failover: bool,
    pub proxy_url: Option<String>,
    pub cost_multiplier: Option<rust_decimal::Decimal>,
    pub id: i64,
    pub name: String,
    pub provider_type: String,
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
    pub supports_include_usage: bool,
    pub websocket_enabled: bool,
    pub beta_features: Vec<String>,
    pub request_overrides: RequestOverrides,
    pub key_selection_strategy: String,
    pub max_attempts: i32,
    pub max_concurrency: Option<i32>,
    pub circuit_breaker_enabled: bool,
    pub circuit_breaker_failure_threshold: i32,
    pub circuit_breaker_open_ms: i64,
    pub circuit_breaker_half_open_success_threshold: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderGroupRef {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderGroup {
    pub id: i64,
    pub name: String,
    pub normalized_name: String,
    pub is_default: bool,
    pub provider_count: i64,
    pub api_key_count: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderGroupMembership {
    pub group_id: i64,
    pub group_name: String,
    pub priority_override: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct UpstreamKey {
    pub id: i64,
    pub provider_id: i64,
    pub name: String,
    pub secret: String,
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpstreamKeyMeta {
    pub id: i64,
    pub provider_id: i64,
    pub name: String,
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpstreamKeyModel {
    pub id: i64,
    pub upstream_key_id: i64,
    pub model_name: String,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct UpstreamEndpoint {
    pub id: i64,
    pub provider_id: i64,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderModel {
    pub id: i64,
    pub provider_id: i64,
    pub upstream_model: String,
    pub alias: Option<String>,
    pub enabled: bool,
    pub available: bool,
    pub responses_via_chat_enabled: bool,
    pub messages_via_chat_enabled: bool,
    #[serde(default)]
    pub messages_via_responses_enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct GatewayModelPolicy {
    pub model_name: String,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelRoute {
    pub id: i64,
    pub model_name: String,
    pub enabled: bool,
    pub provider_ids: Vec<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelAlias {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub mode: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelAliasTarget {
    pub id: i64,
    pub alias_id: i64,
    pub provider_id: i64,
    pub upstream_model: String,
    pub enabled: bool,
    pub priority: i32,
    pub weight: i32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct ModelPrice {
    pub id: i64,
    pub provider_id: Option<i64>,
    pub model_name: String,
    pub price: PriceCard,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiFormat {
    ChatCompletions,
    Responses,
    AnthropicMessages,
    Gemini,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatsDailyRow {
    pub date: String,    // YYYYMMDD (UTC)
    pub api_key_id: i64, // 0 = global
    pub request_success: i64,
    pub request_failed: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub usage_observed_requests: i64,
    pub wait_time_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatsHourlyRow {
    pub bucket_ms: i64,
    pub api_key_id: i64,
    pub provider_id: i64,
    pub endpoint_id: i64,
    pub upstream_key_id: i64,
    pub api_format: String,
    pub model: String,
    pub price_version_id: i64,
    pub price_tier_index: i32,
    pub request_success: i64,
    pub request_failed: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub usage_observed_requests: i64,
    pub wait_time_ms: i64,
    pub latency_lt_500ms: i64,
    pub latency_lt_1000ms: i64,
    pub latency_lt_2000ms: i64,
    pub latency_lt_5000ms: i64,
    pub latency_lt_15000ms: i64,
    pub latency_gte_15000ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug)]
pub struct StatsEventRow {
    pub id: String,
    pub time_ms: i64,
    pub api_key_id: i64,
    pub provider_id: Option<i64>,
    pub endpoint_id: Option<i64>,
    pub upstream_key_id: Option<i64>,
    pub api_format: String,
    pub model: Option<String>,
    pub http_status: Option<i32>,
    pub error_type: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub usage_observed: bool,
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub duration_ms: Option<i64>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsOverviewAggRow {
    pub request_success: i64,
    pub request_failed: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub usage_observed_requests: i64,
    pub wait_time_ms: i64,
    pub latency_lt_500ms: i64,
    pub latency_lt_1000ms: i64,
    pub latency_lt_2000ms: i64,
    pub latency_lt_5000ms: i64,
    pub latency_lt_15000ms: i64,
    pub latency_gte_15000ms: i64,
}

impl StatsOverviewAggRow {
    pub fn accumulate(&mut self, row: &Self) {
        self.request_success += row.request_success;
        self.request_failed += row.request_failed;
        self.input_tokens += row.input_tokens;
        self.output_tokens += row.output_tokens;
        self.cache_read_input_tokens += row.cache_read_input_tokens;
        self.cache_creation_input_tokens += row.cache_creation_input_tokens;
        self.reasoning_output_tokens += row.reasoning_output_tokens;
        self.usage_observed_requests += row.usage_observed_requests;
        self.wait_time_ms += row.wait_time_ms;
        self.latency_lt_500ms += row.latency_lt_500ms;
        self.latency_lt_1000ms += row.latency_lt_1000ms;
        self.latency_lt_2000ms += row.latency_lt_2000ms;
        self.latency_lt_5000ms += row.latency_lt_5000ms;
        self.latency_lt_15000ms += row.latency_lt_15000ms;
        self.latency_gte_15000ms += row.latency_gte_15000ms;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PricingUsageGroupRow {
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StatsUsageBreakdownRow {
    #[serde(skip)]
    pub usage_observed: bool,
    #[serde(skip)]
    pub failed_requests: i64,
    #[serde(skip)]
    pub duration_ms_sum: i64,
    pub model: Option<String>,
    pub provider_id: Option<i64>,
    pub provider_name: Option<String>,
    pub price_version_id: Option<i64>,
    #[serde(rename = "tier_index")]
    pub price_tier_index: Option<i32>,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsSeriesCostGroupRow {
    pub bucket_start_ms: i64,
    pub provider_id: Option<i64>,
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsApiKeyBreakdownRow {
    pub api_key_id: i64,
    pub api_key_name: Option<String>,
    pub provider_id: Option<i64>,
    pub usage_observed: bool,
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub request_count: i64,
    pub failed_requests: i64,
    pub duration_ms_sum: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsOverviewCubeRow {
    pub bucket_start_ms: i64,
    pub api_key_id: i64,
    pub api_key_name: Option<String>,
    pub provider_id: Option<i64>,
    pub provider_name: Option<String>,
    pub model: Option<String>,
    pub usage_observed: bool,
    pub raw_price_version_id: Option<i64>,
    pub raw_price_tier_index: Option<i32>,
    pub token_mask: i32,
    pub request_count: i64,
    pub agg: StatsOverviewAggRow,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct StatsProviderUsageTotalsRow {
    pub provider_id: i64,
    pub request_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub total_tokens: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct StatsUpstreamKeyUsageRow {
    pub upstream_key_id: i64,
    pub request_success: i64,
    pub request_failed: i64,
    pub total_tokens: i64,
    pub last_bucket_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PricingReconciliationKeyRow {
    pub provider_id: Option<i64>,
    pub model: String,
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub has_input_tokens: bool,
    pub has_output_tokens: bool,
    pub has_cache_read_input_tokens: bool,
    pub has_cache_creation_input_tokens: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct RuntimeSettingRow {
    pub key: String,
    pub value_json: String,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestLogRow {
    pub id: String, // ULID
    pub time_ms: i64,
    pub api_key_id: i64,
    pub provider_id: Option<i64>,
    pub endpoint_id: Option<i64>,
    pub upstream_key_id: Option<i64>,
    pub api_format: String,
    pub upstream_api_format: Option<String>,
    pub model: Option<String>,
    pub http_status: Option<i32>,
    pub error_type: Option<String>,
    pub error_message: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub usage_observed: bool,
    pub price_version_id: Option<i64>,
    pub price_tier_index: Option<i32>,
    pub t_stream_ms: Option<i64>,
    pub t_first_byte_ms: Option<i64>,
    pub t_first_token_ms: Option<i64>,
    pub duration_ms: Option<i64>,
    pub span_kind: String,
    pub transport: String,
    pub parent_id: Option<String>,
    pub ws_session_id: Option<String>,
    pub ttft_source: Option<String>,
    pub requested_reasoning_effort: Option<String>,
    pub upstream_reasoning_effort: Option<String>,
    pub requested_service_tier: Option<String>,
    pub upstream_service_tier: Option<String>,
    pub service_tier: Option<String>,
    pub routing_trace: Option<Value>,
    pub created_at_ms: i64,
}
