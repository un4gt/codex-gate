mod receipt;
mod upstreams;
use base64::Engine;
use http_body_util::{BodyExt, Full, Limited};
use hyper::Uri;
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{HeaderName, SET_COOKIE};
use hyper::{Method, Request, Response, StatusCode};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;

use crate::db::{RequestLogFilter, RequestLogStatusFilter};
use crate::health::{
    EndpointHealthView, ProviderHealthView, UpstreamKeyHealthView, summarize_provider_health,
};
use crate::http::{self, HttpResponse};
use crate::pricing::PriceCard;
use crate::request_overrides::{RequestOverrideContext, RequestOverrideTarget, RequestOverrides};
use crate::state::SharedState;
use crate::types::{
    ApiKeyAuth, ModelAlias, ModelAliasTarget, StatsUsageBreakdownRow, UpstreamEndpoint,
    UpstreamKeyMeta, UpstreamProvider, Usage,
};
use crate::upstream_url;
use crate::util;
use tokio::time as tokio_time;

fn parse_request_log_status_filter(
    raw: Option<&str>,
) -> Result<Option<RequestLogStatusFilter>, &'static str> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some("anomaly") => Ok(Some(RequestLogStatusFilter::Anomaly)),
        Some("2xx_anomaly") => Ok(Some(RequestLogStatusFilter::StreamAnomaly2xx)),
        Some(_) => Err("invalid status_filter"),
    }
}

const ALLOWED_PROVIDER_TYPES: [&str; 6] = [
    "openai",
    "openai_compatible",
    "openai_codex_oauth",
    "openai_compatible_responses",
    "anthropic",
    "gemini",
];
const BETA_FEATURE_RESPONSES_HTTP_TO_WS: &str = "responses-http-to-ws";

// Successful model inventories and endpoint probes are buffered for inspection.
// Keep those buffered payloads bounded; non-success model responses stream through unchanged.
const ADMIN_UPSTREAM_MODELS_BODY_MAX_BYTES: usize = 1024 * 1024;
const ADMIN_UPSTREAM_TEST_BODY_MAX_BYTES: usize = 16 * 1024;
const MILLIS_PER_HOUR: i64 = 3_600_000;
const MILLIS_PER_DAY: i64 = 86_400_000;
const ASIA_SHANGHAI_OFFSET_MS: i64 = 8 * MILLIS_PER_HOUR;
const DEFAULT_LOG_VISIBLE_COLUMNS: [&str; 7] = [
    "time",
    "model",
    "status",
    "duration",
    "total_tokens",
    "cost",
    "api_key",
];
const LOG_COLUMN_IDS: [&str; 18] = [
    "time",
    "model",
    "service_tier",
    "request_path",
    "status",
    "duration",
    "total_tokens",
    "api_key",
    "provider",
    "endpoint",
    "transport",
    "first_byte",
    "ttft",
    "output_rate",
    "reasoning_effort",
    "cost",
    "request_id",
    "error_type",
];
const LEGACY_LOG_USAGE_COLUMN_IDS: [&str; 5] = [
    "input_tokens",
    "output_tokens",
    "cache_read",
    "cache_write",
    "reasoning",
];
const MODEL_COLUMN_IDS: [&str; 12] = [
    "provider",
    "model",
    "alias",
    "native_endpoint",
    "availability",
    "enabled",
    "global",
    "conversion",
    "actions",
    "provider_count",
    "input_price",
    "output_price",
];
const LOG_VISIBLE_COLUMNS_PREFERENCE: &str = "log_visible_columns";
const LOG_COLUMN_WIDTHS_PREFERENCE: &str = "log_column_widths";
const MODEL_COLUMN_WIDTHS_PREFERENCE: &str = "model_column_widths";
const MIN_COLUMN_WIDTH: u16 = 64;
const MAX_COLUMN_WIDTH: u16 = 640;

fn deserialize_present_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn build_info() -> Value {
    serde_json::json!({
        "version": option_env!("FARO_VERSION")
            .or(option_env!("LITTLE_GATE_VERSION"))
            .unwrap_or(concat!("v", env!("CARGO_PKG_VERSION"))),
        "commit": option_env!("FARO_COMMIT")
            .or(option_env!("LITTLE_GATE_COMMIT"))
            .unwrap_or("unknown"),
    })
}

fn stats_window(period: &str, now_ms: i64) -> Option<(i64, i64)> {
    use chrono::Datelike;
    match period {
        "today" => {
            let today = ((now_ms + ASIA_SHANGHAI_OFFSET_MS) / MILLIS_PER_DAY) * MILLIS_PER_DAY
                - ASIA_SHANGHAI_OFFSET_MS;
            Some((today, now_ms))
        }
        "7h" => Some((now_ms.saturating_sub(7 * MILLIS_PER_HOUR), now_ms)),
        "24h" => Some((now_ms.saturating_sub(24 * MILLIS_PER_HOUR), now_ms)),
        "week" | "7d" => Some((now_ms.saturating_sub(7 * MILLIS_PER_DAY), now_ms)),
        "month" | "30d" => Some((now_ms.saturating_sub(30 * MILLIS_PER_DAY), now_ms)),
        "this_month" => {
            let dt = chrono::DateTime::from_timestamp_millis(now_ms)?
                .with_timezone(&chrono_tz::Asia::Shanghai);
            let first_day = chrono::NaiveDate::from_ymd_opt(dt.year(), dt.month(), 1)?;
            let start = first_day
                .and_hms_opt(0, 0, 0)?
                .and_local_timezone(chrono_tz::Asia::Shanghai)
                .earliest()?;
            Some((start.timestamp_millis(), now_ms))
        }
        _ => None,
    }
}

fn resolve_stats_overview_window(
    query: Option<&str>,
    period: &str,
    now_ms: i64,
) -> Result<(i64, i64), &'static str> {
    if period == "custom" {
        if let (Some(start_raw), Some(end_raw)) = (
            query_string(query, "start_date"),
            query_string(query, "end_date"),
        ) {
            let start_date = chrono::NaiveDate::parse_from_str(start_raw.trim(), "%Y-%m-%d")
                .map_err(|_| "invalid start_date (expected YYYY-MM-DD)")?;
            let end_date = chrono::NaiveDate::parse_from_str(end_raw.trim(), "%Y-%m-%d")
                .map_err(|_| "invalid end_date (expected YYYY-MM-DD)")?;
            if start_date > end_date {
                return Err("start_date must be <= end_date");
            }
            if (end_date - start_date).num_days() > 366 {
                return Err("custom date range must be at most 366 days");
            }
            let from_ms = start_date
                .and_hms_opt(0, 0, 0)
                .and_then(|dt| dt.and_local_timezone(chrono_tz::Asia::Shanghai).earliest())
                .ok_or("invalid start_date")?
                .timestamp_millis();
            let end_next = end_date
                .succ_opt()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .and_then(|dt| dt.and_local_timezone(chrono_tz::Asia::Shanghai).earliest())
                .ok_or("invalid end_date")?
                .timestamp_millis();
            let mut to_ms = end_next.saturating_sub(1);
            if from_ms <= now_ms && to_ms > now_ms {
                to_ms = now_ms;
            }
            return Ok((from_ms, to_ms));
        }
        if let (Some(from_ms), Some(to_ms)) =
            (query_i64(query, "from_ms"), query_i64(query, "to_ms"))
        {
            if from_ms > to_ms {
                return Err("from_ms must be <= to_ms");
            }
            if to_ms.saturating_sub(from_ms) > 366 * MILLIS_PER_DAY {
                return Err("custom time range must be at most 366 days");
            }
            return Ok((from_ms, to_ms));
        }
        return Err("custom period requires start_date/end_date or from_ms/to_ms");
    }
    stats_window(period, now_ms).ok_or("invalid period")
}

pub async fn handle(mut req: Request<Incoming>, state: SharedState) -> HttpResponse {
    if let Some(resp) = require_admin(&req, &state) {
        return resp;
    }

    let original_path = req.uri().path().to_string();
    if original_path == "/api/v1/model-route-policies"
        && matches!(*req.method(), Method::GET | Method::PUT | Method::DELETE)
    {
        return upstreams::routes(req, state).await;
    }
    if original_path == "/api/v1/upstream-migration" && req.method() == Method::GET {
        return match state.db.migration_report().await {
            Ok(v) => http::json(StatusCode::OK, &v),
            Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    }
    if original_path == "/api/v1/upstreams" || original_path.starts_with("/api/v1/upstreams/") {
        if req.method() == Method::GET {
            if original_path == "/api/v1/upstreams" {
                return upstreams::read(state, None, false).await;
            }
            let suffix = original_path.trim_start_matches("/api/v1/upstreams/");
            let raw = suffix.trim_end_matches("/runtime");
            if let Ok(id) = raw.parse::<i64>() {
                return upstreams::read(state, Some(id), suffix.ends_with("/runtime")).await;
            }
        }
        req.extensions_mut().insert(UpstreamApi);
        let path = req
            .uri()
            .to_string()
            .replacen("/api/v1/upstreams", "/api/v1/providers", 1);
        match path.parse() {
            Ok(uri) => *req.uri_mut() = uri,
            Err(_) => return http::json_error(StatusCode::BAD_REQUEST, "invalid upstream path"),
        };
    }
    let path = req.uri().path();
    let method = req.method().clone();

    if path == "/api/v1/notifications" || path.starts_with("/api/v1/notifications/") {
        return crate::notification::handle_admin(req, state).await;
    }

    if path == "/api/v1/price-sync" || path.starts_with("/api/v1/price-sync/") {
        return crate::price_sync::handle(req, state).await;
    }
    if path == "/api/v1/codex-version" || path.starts_with("/api/v1/codex-version/") {
        return crate::codex_version::handle(req, state).await;
    }
    match (method, path) {
        (Method::GET, "/api/v1/ping") => return http::text(StatusCode::OK, "pong\n"),
        (Method::POST, "/api/v1/cli-auth/approve") => {
            return crate::cli_auth::handle_approve(req, state).await;
        }

        (Method::GET, "/api/v1/api-keys") => return list_api_keys(req, state).await,
        (Method::POST, "/api/v1/api-keys") => return create_api_key(req, state).await,

        (Method::GET, "/api/v1/provider-groups") => return list_provider_groups(req, state).await,
        (Method::POST, "/api/v1/provider-groups") => {
            return create_provider_group(req, state).await;
        }

        (Method::GET, "/api/v1/providers") => return list_providers(req, state).await,
        (Method::POST, "/api/v1/providers") => return create_provider(req, state).await,
        (Method::POST, "/api/v1/providers/models/preview") => {
            return preview_draft_upstream_models(req, state).await;
        }
        (Method::GET, "/api/v1/provider-models") => {
            return list_all_provider_models(req, state).await;
        }
        (Method::GET, "/api/v1/console-preferences") => {
            return console_preferences(req, state).await;
        }
        (Method::PATCH, "/api/v1/console-preferences") => {
            return patch_console_preferences(req, state).await;
        }

        (Method::GET, "/api/v1/routes") => return list_routes(req, state).await,
        (Method::GET, "/api/v1/prices") => return list_prices(req, state).await,
        (Method::POST, "/api/v1/prices") => return create_price(req, state).await,
        (Method::GET, "/api/v1/system/config") => return system_config(req, state).await,
        (Method::GET, "/api/v1/config/backup") => {
            return crate::config_backup::export_backup(req, state).await;
        }
        (Method::POST, "/api/v1/config/restore") => {
            return crate::config_backup::restore_backup(req, state).await;
        }
        (Method::GET, "/api/v1/runtime-settings") => return runtime_settings(req, state).await,
        (Method::PATCH, "/api/v1/runtime-settings") => {
            return patch_runtime_setting(req, state).await;
        }
        (Method::POST, "/api/v1/runtime-settings/env-preview") => {
            return runtime_settings_env_preview(req, state).await;
        }
        (Method::GET, "/api/v1/gateway-models") => return list_gateway_models(req, state).await,
        (Method::PATCH, "/api/v1/gateway-models") => return patch_gateway_model(req, state).await,
        (Method::GET, "/api/v1/model-aliases") => return list_model_aliases(req, state).await,
        (Method::POST, "/api/v1/model-aliases") => return create_model_alias(req, state).await,

        (Method::GET, "/api/v1/stats/daily") => return stats_daily(req, state).await,
        (Method::GET, "/api/v1/stats/receipt") => return receipt::handle(req, state).await,
        (Method::GET, "/api/v1/stats/overview") => return stats_overview(req, state).await,
        (Method::GET, "/api/v1/stats/live") => return stats_live(req, state).await,
        (Method::GET, "/api/v1/logs") => return list_logs(req, state).await,
        (Method::GET, "/api/v1/logs/endpoints") => return upstreams::log_endpoints(state).await,
        _ => {}
    }

    // Prefix routes (IDs)
    if path.starts_with("/api/v1/api-keys/") {
        if req.method() == Method::PATCH {
            return update_api_key(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_api_key(req, state).await;
        }
    }
    if path.starts_with("/api/v1/provider-groups/") {
        if req.method() == Method::PATCH {
            return update_provider_group(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_provider_group(req, state).await;
        }
    }
    if path.starts_with("/api/v1/providers/") {
        if req.method() == Method::POST && path.ends_with("/codex-oauth/sessions") {
            return start_codex_oauth_session(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/test") {
            return test_upstream_model(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/circuit/reset") {
            return reset_provider_circuit(req, state).await;
        }
        if req.method() == Method::PATCH {
            return update_provider(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_provider(req, state).await;
        }
        if req.method() == Method::PUT
            && (path.ends_with("/endpoints/order") || path.ends_with("/keys/order"))
        {
            return reorder_provider_children(req, state).await;
        }
        if req.method() == Method::GET && path.ends_with("/endpoints") {
            return list_provider_endpoints(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/endpoints") {
            return create_provider_endpoint(req, state).await;
        }
        if req.method() == Method::GET && path.ends_with("/keys") {
            return list_provider_keys(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/keys/batch") {
            return batch_create_provider_keys(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/keys") {
            return create_provider_key(req, state).await;
        }
        if req.method() == Method::GET && path.ends_with("/models") {
            return list_provider_models(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/models/preview") {
            return preview_existing_provider_models(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/models/sync") {
            return sync_provider_models(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/models") {
            return add_provider_models(req, state).await;
        }
    }
    if path.starts_with("/api/v1/codex-oauth/sessions/") {
        if req.method() == Method::POST && path.ends_with("/callback") {
            return submit_codex_oauth_callback(req, state).await;
        }
        if req.method() == Method::GET {
            return get_codex_oauth_session(req, state).await;
        }
        if req.method() == Method::DELETE {
            return cancel_codex_oauth_session(req, state).await;
        }
    }
    if path.starts_with("/api/v1/endpoints/") {
        if req.method() == Method::PATCH {
            return update_endpoint(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_endpoint(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/test") {
            return test_endpoint(req, state).await;
        }
    }
    if path.starts_with("/api/v1/keys/") {
        if req.method() == Method::POST && path.ends_with("/test") {
            return test_upstream_key(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/codex-oauth/quota/refresh") {
            return refresh_codex_oauth_quota(req, state).await;
        }
        if req.method() == Method::PATCH {
            return update_key(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_key(req, state).await;
        }
        if req.method() == Method::GET && path.ends_with("/models") {
            return list_key_models(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/models/sync") {
            return sync_key_models(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/models") {
            return add_key_models(req, state).await;
        }
    }
    if path.starts_with("/api/v1/provider-models/") {
        if req.method() == Method::PATCH {
            return patch_provider_model(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_provider_model(req, state).await;
        }
    }
    if path.starts_with("/api/v1/model-aliases/") {
        if req.method() == Method::PATCH && !path.ends_with("/targets") {
            return patch_model_alias(req, state).await;
        }
        if req.method() == Method::DELETE && !path.ends_with("/targets") {
            return delete_model_alias(req, state).await;
        }
        if req.method() == Method::GET && path.ends_with("/targets") {
            return list_model_alias_targets(req, state).await;
        }
        if req.method() == Method::POST && path.ends_with("/targets") {
            return create_model_alias_target(req, state).await;
        }
    }
    if path.starts_with("/api/v1/model-alias-targets/") {
        if req.method() == Method::PATCH {
            return patch_model_alias_target(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_model_alias_target(req, state).await;
        }
    }
    if path.starts_with("/api/v1/key-models/") {
        if req.method() == Method::PATCH {
            return patch_key_model(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_key_model(req, state).await;
        }
    }
    if path.starts_with("/api/v1/routes/") && req.method() == Method::PUT {
        return upsert_route(req, state).await;
    }
    if path.starts_with("/api/v1/prices/") {
        if req.method() == Method::GET {
            return get_price(req, state).await;
        }
        if req.method() == Method::PATCH {
            return update_price(req, state).await;
        }
        if req.method() == Method::DELETE {
            return delete_price(req, state).await;
        }
    }

    http::json_error(StatusCode::NOT_FOUND, "not found")
}

fn require_admin(req: &Request<Incoming>, state: &SharedState) -> Option<HttpResponse> {
    let Some(token) = http::bearer_token(req) else {
        return Some(http::json_error(
            StatusCode::UNAUTHORIZED,
            "missing bearer token",
        ));
    };
    if token != state.config.admin_token {
        return Some(http::json_error(StatusCode::UNAUTHORIZED, "invalid token"));
    }
    None
}

#[derive(Debug, Serialize)]
struct ConsolePreferencesResponse {
    log_visible_columns: Vec<String>,
    log_column_widths: HashMap<String, u16>,
    model_column_widths: HashMap<String, u16>,
}

async fn console_preferences(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    match load_console_preferences(&state).await {
        Ok(preferences) => http::json(StatusCode::OK, &preferences),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchConsolePreferencesReq {
    log_visible_columns: Option<Vec<String>>,
    log_column_widths: Option<HashMap<String, u16>>,
    model_column_widths: Option<HashMap<String, u16>>,
}

async fn patch_console_preferences(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, patch, _) = match http::read_json_limited::<PatchConsolePreferencesReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    if patch.log_visible_columns.is_none()
        && patch.log_column_widths.is_none()
        && patch.model_column_widths.is_none()
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "at least one console preference is required",
        );
    }

    if let Some(columns) = patch.log_visible_columns {
        let columns = match normalize_log_visible_columns(&columns) {
            Ok(columns) => columns,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        };
        let value_json = match serde_json::to_string(&columns) {
            Ok(value) => value,
            Err(error) => {
                return http::json_error(StatusCode::BAD_REQUEST, error.to_string());
            }
        };
        if let Err(error) = state
            .db
            .upsert_console_preference(LOG_VISIBLE_COLUMNS_PREFERENCE, &value_json, util::now_ms())
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    }

    if let Some(widths) = patch.log_column_widths {
        if let Err(message) = validate_column_widths(&widths, &LOG_COLUMN_IDS) {
            return http::json_error(StatusCode::BAD_REQUEST, message);
        }
        if let Err(response) =
            store_console_column_widths(&state, LOG_COLUMN_WIDTHS_PREFERENCE, &widths).await
        {
            return *response;
        }
    }

    if let Some(widths) = patch.model_column_widths {
        if let Err(message) = validate_column_widths(&widths, &MODEL_COLUMN_IDS) {
            return http::json_error(StatusCode::BAD_REQUEST, message);
        }
        if let Err(response) =
            store_console_column_widths(&state, MODEL_COLUMN_WIDTHS_PREFERENCE, &widths).await
        {
            return *response;
        }
    }

    match load_console_preferences(&state).await {
        Ok(preferences) => http::json(StatusCode::OK, &preferences),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

async fn load_console_preferences(
    state: &SharedState,
) -> Result<ConsolePreferencesResponse, String> {
    let columns = match state
        .db
        .get_console_preference(LOG_VISIBLE_COLUMNS_PREFERENCE)
        .await
        .map_err(|error| error.to_string())?
    {
        Some(raw) => serde_json::from_str::<Vec<String>>(&raw)
            .ok()
            .and_then(|columns| normalize_log_visible_columns(&columns).ok())
            .unwrap_or_else(default_log_visible_columns),
        None => default_log_visible_columns(),
    };
    let log_column_widths =
        load_console_column_widths(state, LOG_COLUMN_WIDTHS_PREFERENCE, &LOG_COLUMN_IDS).await?;
    let model_column_widths =
        load_console_column_widths(state, MODEL_COLUMN_WIDTHS_PREFERENCE, &MODEL_COLUMN_IDS)
            .await?;

    Ok(ConsolePreferencesResponse {
        log_visible_columns: columns,
        log_column_widths,
        model_column_widths,
    })
}

async fn load_console_column_widths(
    state: &SharedState,
    preference_key: &str,
    allowed_columns: &[&str],
) -> Result<HashMap<String, u16>, String> {
    let Some(raw) = state
        .db
        .get_console_preference(preference_key)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(HashMap::new());
    };
    let widths = serde_json::from_str::<HashMap<String, u16>>(&raw).unwrap_or_default();
    if validate_column_widths(&widths, allowed_columns).is_err() {
        return Ok(HashMap::new());
    }
    Ok(widths)
}

async fn store_console_column_widths(
    state: &SharedState,
    preference_key: &str,
    widths: &HashMap<String, u16>,
) -> Result<(), Box<HttpResponse>> {
    let value_json = serde_json::to_string(widths)
        .map_err(|error| Box::new(http::json_error(StatusCode::BAD_REQUEST, error.to_string())))?;
    state
        .db
        .upsert_console_preference(preference_key, &value_json, util::now_ms())
        .await
        .map_err(|error| {
            Box::new(http::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                error.to_string(),
            ))
        })
}

fn normalize_log_visible_columns(columns: &[String]) -> Result<Vec<String>, &'static str> {
    if columns.is_empty() {
        return Err("log_visible_columns must not be empty");
    }
    let mut seen_input = std::collections::HashSet::with_capacity(columns.len());
    let mut seen_output = std::collections::HashSet::with_capacity(columns.len());
    let mut normalized = Vec::with_capacity(columns.len());
    for column in columns {
        if !seen_input.insert(column.as_str()) {
            return Err("log_visible_columns contains duplicate columns");
        }
        let canonical = if LEGACY_LOG_USAGE_COLUMN_IDS.contains(&column.as_str()) {
            "total_tokens"
        } else if LOG_COLUMN_IDS.contains(&column.as_str()) {
            column.as_str()
        } else {
            return Err("log_visible_columns contains an unknown column");
        };
        if seen_output.insert(canonical) {
            normalized.push(canonical.to_string());
        }
    }
    if normalized.is_empty() {
        return Err("log_visible_columns must not be empty");
    }
    Ok(normalized)
}

fn validate_column_widths(
    widths: &HashMap<String, u16>,
    allowed_columns: &[&str],
) -> Result<(), &'static str> {
    for (column, width) in widths {
        if !allowed_columns.contains(&column.as_str()) {
            return Err("column widths contain an unknown column");
        }
        if !(MIN_COLUMN_WIDTH..=MAX_COLUMN_WIDTH).contains(width) {
            return Err("column width must be between 64 and 640");
        }
    }
    Ok(())
}

fn default_log_visible_columns() -> Vec<String> {
    DEFAULT_LOG_VISIBLE_COLUMNS
        .iter()
        .map(|column| (*column).to_string())
        .collect()
}

async fn list_provider_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/models") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };

    match state.db.list_provider_models_by_provider(provider_id).await {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_all_provider_models(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (models, providers) = match tokio::try_join!(
        state.db.list_all_provider_models(),
        state.db.list_upstream_providers(),
    ) {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let model_names = models
        .iter()
        .map(|model| model.upstream_model.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let display = match state.db.cloud_display_for_models(&model_names).await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let providers = providers
        .into_iter()
        .map(|provider| (provider.id, provider))
        .collect::<HashMap<_, _>>();
    let payload = models
        .into_iter()
        .filter_map(|model| {
            let provider = providers.get(&model.provider_id)?;
            let native_api_formats: &[&str] = match provider.provider_type.as_str() {
                "openai" => &["chat_completions", "responses"],
                "openai_compatible" => &["chat_completions"],
                "openai_codex_oauth" => &["responses"],
                "openai_compatible_responses" => &["responses"],
                "anthropic" => &["messages"],
                "gemini" => &["gemini"],
                _ => &[],
            };
            Some(serde_json::json!({
                "id": model.id,
                "provider_id": model.provider_id,
                "provider_name": provider.name,
                "provider_type": provider.provider_type,
                "display": display.get(&model.upstream_model),
                "upstream_model": model.upstream_model,
                "alias": model.alias,
                "enabled": model.enabled,
                "available": model.available,
                "responses_via_chat_enabled": model.responses_via_chat_enabled,
                "messages_via_chat_enabled": model.messages_via_chat_enabled,
                "native_api_formats": native_api_formats,
                "created_at_ms": model.created_at_ms,
                "updated_at_ms": model.updated_at_ms,
            }))
        })
        .collect::<Vec<_>>();
    http::json(StatusCode::OK, &payload)
}

async fn fetch_upstream_model_ids(
    state: &SharedState,
    base_url: &str,
    key_secret: &str,
    provider: &UpstreamProvider,
) -> Result<Vec<String>, Box<HttpResponse>> {
    let is_anthropic = provider.provider_type == "anthropic";
    let is_gemini = provider.provider_type == crate::gemini::PROVIDER_TYPE;
    let max_pages = if is_gemini { 5 } else { 1 };
    let mut page_token: Option<String> = None;
    let mut models = Vec::new();

    for _ in 0..max_pages {
        let endpoint = match page_token.as_deref() {
            Some(token) => format!("/models?pageToken={}", encode_query_component(token)),
            None => "/models".to_string(),
        };
        let uri = if is_gemini {
            upstream_url::build_upstream_uri_with_default_base(
                base_url,
                &endpoint,
                crate::gemini::DEFAULT_BASE_PATH,
            )
        } else {
            upstream_url::build_upstream_uri(base_url, &endpoint)
        }
        .map_err(|error| Box::new(http::json_error(StatusCode::BAD_REQUEST, error)))?;

        let mut builder = Request::builder().method(Method::GET).uri(uri);
        if is_anthropic {
            builder = builder.header("anthropic-version", crate::anthropic::VERSION);
        } else if !is_gemini {
            builder = builder.header("Authorization", format!("Bearer {key_secret}"));
        }
        let mut upstream_req = builder.body(Full::new(Bytes::new())).map_err(|error| {
            Box::new(http::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                error.to_string(),
            ))
        })?;
        if is_anthropic {
            crate::anthropic::apply_upstream_auth(upstream_req.headers_mut(), key_secret);
        } else if is_gemini {
            crate::gemini::apply_upstream_auth(upstream_req.headers_mut(), key_secret);
        }
        provider
            .request_overrides
            .apply_headers_for_target(
                upstream_req.headers_mut(),
                RequestOverrideTarget::Models,
                &RequestOverrideContext::new(),
            )
            .map_err(|error| {
                Box::new(http::json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to apply provider request header overrides: {error}"),
                ))
            })?;

        let global_proxy = state.runtime_settings.outbound_proxy_url();
        let effective_proxy = crate::upstream::resolve_effective_proxy(
            provider.proxy_url.as_deref(),
            global_proxy.as_deref(),
        );
        let response = match tokio_time::timeout(
            state.config.upstream_request_timeout,
            state
                .upstream
                .request_with_proxy(upstream_req, effective_proxy),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                return Err(Box::new(http::json_error(StatusCode::BAD_GATEWAY, error)));
            }
            Err(_) => {
                return Err(Box::new(http::json_error(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!("timeout after {:?}", state.config.upstream_request_timeout),
                )));
            }
        };

        if response.status() != StatusCode::OK {
            return Err(Box::new(passthrough_upstream_response(response)));
        }
        let body_bytes = Limited::new(response.into_body(), ADMIN_UPSTREAM_MODELS_BODY_MAX_BYTES)
            .collect()
            .await
            .map_err(|error| {
                Box::new(http::json_error(StatusCode::BAD_GATEWAY, error.to_string()))
            })?
            .to_bytes();

        let parsed: Value = serde_json::from_slice(&body_bytes).map_err(|error| {
            Box::new(http::json_error(
                StatusCode::BAD_GATEWAY,
                format!("invalid json: {error}"),
            ))
        })?;
        if is_gemini {
            models.extend(crate::gemini::extract_model_ids(&parsed));
            page_token = parsed
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string);
            if page_token.is_none() {
                break;
            }
        } else {
            models.extend(
                [parsed.get("data"), parsed.get("models")]
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_array)
                    .flat_map(|items| items.iter())
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string),
            );
            break;
        }
    }
    models.sort();
    models.dedup();

    if models.is_empty() {
        return Err(Box::new(http::json_error(
            StatusCode::BAD_GATEWAY,
            "empty model list",
        )));
    }
    Ok(models)
}

fn encode_query_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn passthrough_upstream_response<B>(response: Response<B>) -> HttpResponse
where
    B: Body<Data = Bytes> + Send + Sync + 'static,
    B::Error: Into<http::BoxError>,
{
    let (mut parts, body) = response.into_parts();
    crate::proxy::sanitize_hop_headers(&mut parts.headers);
    parts.headers.insert(
        HeaderName::from_static("x-faro-upstream-error"),
        hyper::header::HeaderValue::from_static("1"),
    );
    parts.headers.remove(SET_COOKIE);
    parts.headers.remove(HeaderName::from_static("set-cookie2"));
    Response::from_parts(parts, http::boxed(body))
}

#[derive(Debug, Default, Deserialize)]
struct SyncProviderModelsReq {
    #[serde(default, alias = "selectedModels")]
    selected_models: Option<Vec<String>>,
    #[serde(default, alias = "remoteModels")]
    remote_models: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct PreviewUpstreamModelsReq {
    #[serde(alias = "providerType")]
    provider_type: String,
    #[serde(default)]
    endpoints: Vec<String>,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default, alias = "proxyUrl")]
    proxy_url: Option<String>,
    #[serde(default, alias = "requestOverrides")]
    request_overrides: RequestOverrides,
}

fn normalize_model_id_list(items: Vec<String>) -> Vec<String> {
    let mut models = items
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    models
}

async fn preview_draft_upstream_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _raw) = match http::read_json_limited::<PreviewUpstreamModelsReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    let provider_type = body.provider_type.trim();
    if provider_type.is_empty() || !is_valid_provider_type(provider_type) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider_type");
    }
    if provider_type == crate::codex_oauth::PROVIDER_TYPE {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "Codex OAuth models require logging in after creating the upstream",
        );
    }
    if let Err(message) = body.request_overrides.validate() {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }
    let proxy_url = match body.proxy_url {
        Some(raw) => match crate::upstream::validate_proxy_url(&raw) {
            Ok(value) => value,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        },
        None => None,
    };
    let mut normalized_endpoints = Vec::new();
    for raw_url in body.endpoints {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            continue;
        }
        match upstream_url::normalize_base_url(trimmed) {
            Ok(url) => normalized_endpoints.push(url),
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        }
    }
    if normalized_endpoints.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "at least one endpoint is required");
    }
    let keys = body
        .keys
        .into_iter()
        .map(|secret| secret.trim().to_string())
        .filter(|secret| !secret.is_empty())
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "at least one API key is required");
    }

    let draft_provider = crate::types::UpstreamProvider {
        id: 0,
        name: "preview".into(),
        provider_type: provider_type.into(),
        enabled: true,
        priority: 100,
        weight: 1,
        supports_include_usage: true,
        websocket_enabled: false,
        beta_features: Vec::new(),
        request_overrides: body.request_overrides,
        key_selection_strategy: "round_robin".into(),
        max_attempts: 1,
        max_concurrency: None,
        circuit_breaker_enabled: false,
        circuit_breaker_failure_threshold: 3,
        circuit_breaker_open_ms: 30_000,
        circuit_breaker_half_open_success_threshold: 2,
        request_timeout_ms: None,
        endpoint_failover: true,
        proxy_url,
        cost_multiplier: None,
    };

    let mut last_error: Option<Box<HttpResponse>> = None;
    let mut tries = 0usize;
    'probe: for base_url in &normalized_endpoints {
        for secret in &keys {
            tries += 1;
            match fetch_upstream_model_ids(&state, base_url, secret, &draft_provider).await {
                Ok(models) => {
                    return http::json(StatusCode::OK, &serde_json::json!({ "models": models }));
                }
                Err(err_resp) => {
                    last_error = Some(err_resp);
                    if tries >= 4 {
                        break 'probe;
                    }
                }
            }
        }
    }

    match last_error {
        Some(resp) => *resp,
        None => http::json_error(StatusCode::BAD_GATEWAY, "failed to fetch upstream models"),
    }
}

async fn fetch_existing_provider_remote_models(
    provider_id: i64,
    state: &SharedState,
) -> Result<Vec<String>, Box<HttpResponse>> {
    let snap = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .map_err(|e| Box::new(http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e)))?;

    let Some(provider) = snap.providers.iter().find(|p| p.id == provider_id) else {
        return Err(Box::new(http::json_error(
            StatusCode::NOT_FOUND,
            "provider not found",
        )));
    };

    let now_ms = util::now_ms();
    let keys = snap
        .keys_by_provider
        .get(&provider_id)
        .map(|items| items.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let ranked_keys =
        crate::selector::rank_key_refs_with_health(&keys, &state.upstream_key_health, now_ms);

    if provider.provider_type == crate::codex_oauth::PROVIDER_TYPE {
        let mut last_error = None;
        let mut succeeded = false;
        let mut merged_models = std::collections::BTreeSet::new();
        for key in &ranked_keys {
            if !snap.codex_oauth_by_key.get(&key.id).is_some_and(|account| {
                account.auth_status == crate::codex_oauth::AUTH_STATUS_ACTIVE
            }) {
                continue;
            }
            match state.codex_oauth.fetch_models(state, key.id).await {
                Ok(models) => {
                    succeeded = true;
                    merged_models.extend(models);
                }
                Err(error) => last_error = Some(error),
            }
        }
        if !succeeded {
            return Err(Box::new(last_error.map_or_else(
                || {
                    http::json_error(
                        StatusCode::CONFLICT,
                        "no active Codex OAuth account is available",
                    )
                },
                codex_oauth_error_response,
            )));
        }
        return Ok(merged_models.into_iter().collect());
    }

    let Some(key) = ranked_keys.first() else {
        return Err(Box::new(http::json_error(
            StatusCode::CONFLICT,
            "no available upstream keys",
        )));
    };

    let endpoints = snap
        .endpoints_by_provider
        .get(&provider_id)
        .map(|items| items.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let ranked_endpoints = crate::selector::rank_endpoint_refs_with_health(
        &endpoints,
        &state.endpoint_health,
        state.config.endpoint_selector_strategy,
        now_ms,
    );
    let Some(endpoint) = ranked_endpoints.first() else {
        return Err(Box::new(http::json_error(
            StatusCode::CONFLICT,
            "no available upstream endpoints",
        )));
    };

    fetch_upstream_model_ids(state, &endpoint.base_url, &key.secret, provider).await
}

async fn preview_existing_provider_models(
    req: Request<Incoming>,
    state: SharedState,
) -> HttpResponse {
    let Some(provider_id) = parse_provider_id_with_suffix(req.uri().path(), "/models/preview")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let remote_models = match fetch_existing_provider_remote_models(provider_id, &state).await {
        Ok(models) => models,
        Err(resp) => return *resp,
    };
    let existing_models = match state.db.list_provider_models_by_provider(provider_id).await {
        Ok(items) => items,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "remote_models": remote_models,
            "existing_models": existing_models,
        }),
    )
}

async fn sync_provider_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let id = parse_provider_id_with_suffix(req.uri().path(), "/models/sync");
    let started_at_ms = util::now_ms();
    let response = sync_provider_models_inner(req, state.clone()).await;
    if let Some(id) = id
        && response.status() != StatusCode::NOT_FOUND
        && let Err(e) = state
            .db
            .record_model_sync(id, started_at_ms, response.status().as_u16())
            .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    response
}

async fn sync_provider_models_inner(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(provider_id) = parse_provider_id_with_suffix(req.uri().path(), "/models/sync") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let raw_bytes = match Limited::new(req.into_body(), state.config.max_request_bytes)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
            return http::json_error(StatusCode::BAD_REQUEST, format!("invalid body: {err}"));
        }
    };
    let sync_req: SyncProviderModelsReq = if raw_bytes.iter().all(u8::is_ascii_whitespace) {
        SyncProviderModelsReq::default()
    } else {
        match serde_json::from_slice(&raw_bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                return http::json_error(StatusCode::BAD_REQUEST, format!("invalid json: {err}"));
            }
        }
    };

    if let Some(selected_raw) = sync_req.selected_models {
        let providers = match state.db.list_upstream_providers().await {
            Ok(items) => items,
            Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if !providers.iter().any(|p| p.id == provider_id) {
            return http::json_error(StatusCode::NOT_FOUND, "provider not found");
        }
        let selected = normalize_model_id_list(selected_raw);
        let remote = sync_req.remote_models.map(normalize_model_id_list);
        if let Err(e) = state
            .db
            .apply_selected_provider_models(
                provider_id,
                &selected,
                remote.as_deref(),
                util::now_ms(),
            )
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        state.caches.upstream.invalidate();
        crate::price_sync::reconcile_inventory_prices(&state).await;
        return match state.db.list_provider_models_by_provider(provider_id).await {
            Ok(items) => http::json(StatusCode::OK, &items),
            Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    }

    let models = match fetch_existing_provider_remote_models(provider_id, &state).await {
        Ok(models) => models,
        Err(response) => return *response,
    };

    if let Err(e) = state
        .db
        .upsert_provider_models(provider_id, &models, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    state.caches.upstream.invalidate();
    crate::price_sync::reconcile_inventory_prices(&state).await;

    match state.db.list_provider_models_by_provider(provider_id).await {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn add_provider_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/models") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };

    let (_, body, _raw) =
        match http::read_json_limited::<AddKeyModelsReq>(req, state.config.max_request_bytes).await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };

    let mut models = body
        .models
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();
    if models.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "models is empty");
    }

    let providers = match state.db.list_upstream_providers().await {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if !providers.iter().any(|provider| provider.id == provider_id) {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    }

    if let Err(e) = state
        .db
        .add_provider_models(provider_id, &models, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    state.caches.upstream.invalidate();
    crate::price_sync::reconcile_inventory_prices(&state).await;
    match state.db.list_provider_models_by_provider(provider_id).await {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn patch_provider_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(model_id) = parse_id_suffix(path, "/api/v1/provider-models/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid model id");
    };

    let (_, patch, _raw) = match http::read_json_limited::<crate::db::ProviderModelPatch>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    let enable_chat = patch.responses_via_chat_enabled == Some(true)
        || patch.messages_via_chat_enabled == Some(true);
    let enable_responses = patch.messages_via_responses_enabled == Some(true);
    if enable_chat || enable_responses {
        let (models, providers) = match tokio::try_join!(
            state.db.list_all_provider_models(),
            state.db.list_upstream_providers(),
        ) {
            Ok(value) => value,
            Err(error) => {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        };
        let Some(model) = models.iter().find(|model| model.id == model_id) else {
            return http::json_error(StatusCode::NOT_FOUND, "model not found");
        };
        let provider_type = providers
            .iter()
            .find(|provider| provider.id == model.provider_id)
            .map(|provider| provider.provider_type.as_str());
        if enable_chat && provider_type != Some("openai_compatible") {
            return http::json_error(
                StatusCode::BAD_REQUEST,
                "chat conversion flags are only valid for openai_compatible models",
            );
        }
        if enable_responses
            && !matches!(
                provider_type,
                Some("openai" | "openai_compatible_responses")
            )
        {
            return http::json_error(
                StatusCode::BAD_REQUEST,
                "Responses-to-Messages conversion requires an openai or openai_compatible_responses provider",
            );
        }
    }

    let updated_alias = patch.alias.is_some();
    if let Err(e) = state
        .db
        .update_provider_model(model_id, patch, util::now_ms())
        .await
    {
        let message = e.to_string();
        if message.contains("idx_provider_models_alias_unique")
            || message.contains("provider_models.alias")
            || message.contains("UNIQUE constraint failed")
        {
            return http::json_error(StatusCode::CONFLICT, "alias already exists");
        }
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, message);
    }

    state.caches.upstream.invalidate();
    if updated_alias {
        crate::price_sync::reconcile_inventory_prices(&state).await;
    }
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_provider_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(model_id) = parse_id_suffix(path, "/api/v1/provider-models/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid model id");
    };

    match state.db.delete_provider_model(model_id).await {
        Ok(()) => {
            state.caches.upstream.invalidate();
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_key_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(upstream_key_id) = parse_id_suffix(path, "/api/v1/keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };

    match state
        .db
        .list_upstream_key_models_by_key(upstream_key_id)
        .await
    {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn sync_key_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(upstream_key_id) = parse_id_suffix(path, "/api/v1/keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };

    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    let key_match = snap
        .keys_by_provider
        .iter()
        .find_map(|(provider_id, keys)| {
            keys.iter()
                .find(|key| key.id == upstream_key_id)
                .map(|key| (*provider_id, key))
        });
    let Some((provider_id, key)) = key_match else {
        return http::json_error(StatusCode::NOT_FOUND, "key not found");
    };
    let Some(provider) = snap
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
    else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };

    if provider.provider_type == crate::codex_oauth::PROVIDER_TYPE {
        let models = match state
            .codex_oauth
            .fetch_models(&state, upstream_key_id)
            .await
        {
            Ok(models) => models,
            Err(error) => return codex_oauth_error_response(error),
        };
        let now_ms = util::now_ms();
        if let Err(error) = state
            .db
            .upsert_upstream_key_models(upstream_key_id, &models, now_ms)
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
        if let Err(error) = state
            .db
            .add_provider_models(provider_id, &models, now_ms)
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
        state.caches.upstream.invalidate();
        crate::price_sync::reconcile_inventory_prices(&state).await;
        return match state
            .db
            .list_upstream_key_models_by_key(upstream_key_id)
            .await
        {
            Ok(items) => http::json(StatusCode::OK, &items),
            Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
        };
    }

    let now_ms = util::now_ms();
    let endpoints = snap
        .endpoints_by_provider
        .get(&provider_id)
        .map(|items| items.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let ranked_endpoints = crate::selector::rank_endpoint_refs_with_health(
        &endpoints,
        &state.endpoint_health,
        state.config.endpoint_selector_strategy,
        now_ms,
    );
    let Some(endpoint) = ranked_endpoints.first() else {
        return http::json_error(StatusCode::CONFLICT, "no available upstream endpoints");
    };

    let models =
        match fetch_upstream_model_ids(&state, &endpoint.base_url, &key.secret, provider).await {
            Ok(models) => models,
            Err(response) => return *response,
        };

    let now_ms = util::now_ms();
    if let Err(e) = state
        .db
        .upsert_upstream_key_models(upstream_key_id, &models, now_ms)
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = state
        .db
        .add_provider_models(provider_id, &models, now_ms)
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    state.caches.upstream.invalidate();
    crate::price_sync::reconcile_inventory_prices(&state).await;

    match state
        .db
        .list_upstream_key_models_by_key(upstream_key_id)
        .await
    {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct AddKeyModelsReq {
    models: Vec<String>,
}

async fn add_key_models(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(upstream_key_id) = parse_id_suffix(path, "/api/v1/keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };

    let (_, body, _raw) =
        match http::read_json_limited::<AddKeyModelsReq>(req, state.config.max_request_bytes).await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };

    let mut models = body
        .models
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    models.sort();
    models.dedup();

    if models.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "models is empty");
    }

    let provider_id = match state.db.upstream_key_provider_id(upstream_key_id).await {
        Ok(Some(provider_id)) => provider_id,
        Ok(None) => return http::json_error(StatusCode::NOT_FOUND, "key not found"),
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let now_ms = util::now_ms();
    if let Err(e) = state
        .db
        .upsert_upstream_key_models(upstream_key_id, &models, now_ms)
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = state
        .db
        .add_provider_models(provider_id, &models, now_ms)
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    state.caches.upstream.invalidate();
    crate::price_sync::reconcile_inventory_prices(&state).await;
    match state
        .db
        .list_upstream_key_models_by_key(upstream_key_id)
        .await
    {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct PatchKeyModelReq {
    enabled: bool,
}

async fn patch_key_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(model_id) = parse_id_suffix(path, "/api/v1/key-models/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid model id");
    };

    let (_, patch, _raw) = match http::read_json_limited::<PatchKeyModelReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    if let Err(e) = state
        .db
        .update_upstream_key_model(model_id, patch.enabled, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_key_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(model_id) = parse_id_suffix(path, "/api/v1/key-models/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid model id");
    };

    match state.db.delete_upstream_key_model(model_id).await {
        Ok(()) => {
            state.caches.upstream.invalidate();
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_gateway_models(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    match state.db.list_gateway_model_policies().await {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_model_aliases(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let aliases = match state.db.list_model_aliases().await {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let targets = match state.db.list_model_alias_targets(None).await {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let payload = aliases
        .iter()
        .map(|alias| {
            let alias_targets = targets
                .iter()
                .filter(|target| target.alias_id == alias.id)
                .cloned()
                .collect::<Vec<_>>();
            model_alias_to_json(alias, alias_targets)
        })
        .collect::<Vec<_>>();
    http::json(StatusCode::OK, &payload)
}

#[derive(Debug, Deserialize)]
struct CreateModelAliasReq {
    name: String,
    enabled: Option<bool>,
    mode: Option<String>,
}

async fn create_model_alias(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _raw) =
        match http::read_json_limited::<CreateModelAliasReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    let name = body.name.trim();
    if name.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
    }
    let mode = body.mode.as_deref().unwrap_or("ordered").trim();
    if !is_valid_alias_mode(mode) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid mode");
    }
    match state
        .db
        .insert_model_alias(name, body.enabled.unwrap_or(true), mode, util::now_ms())
        .await
    {
        Ok(id) => {
            if let Err(e) = state.db.sync_model_alias_to_route_policy(id, None).await {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            crate::price_sync::reconcile_inventory_prices(&state).await;
            http::json(StatusCode::OK, &serde_json::json!({ "id": id }))
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct PatchModelAliasReq {
    name: Option<String>,
    enabled: Option<bool>,
    mode: Option<String>,
}

async fn patch_model_alias(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(alias_id) = parse_id_suffix(path, "/api/v1/model-aliases/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid alias id");
    };
    let (_, patch, _raw) =
        match http::read_json_limited::<PatchModelAliasReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    let aliases = match state.db.list_model_aliases().await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(current) = aliases.into_iter().find(|item| item.id == alias_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "alias not found");
    };
    let previous_name = current.name.clone();
    let name = patch.name.unwrap_or(current.name).trim().to_string();
    if name.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
    }
    let mode = patch.mode.unwrap_or(current.mode).trim().to_string();
    if !is_valid_alias_mode(&mode) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid mode");
    }
    let enabled = patch.enabled.unwrap_or(current.enabled);
    match state
        .db
        .update_model_alias(alias_id, &name, enabled, &mode, util::now_ms())
        .await
    {
        Ok(()) => {
            let prev = (previous_name != name).then_some(previous_name.as_str());
            if let Err(e) = state
                .db
                .sync_model_alias_to_route_policy(alias_id, prev)
                .await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            crate::price_sync::reconcile_inventory_prices(&state).await;
            http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_model_alias(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(alias_id) = parse_id_suffix(path, "/api/v1/model-aliases/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid alias id");
    };
    let alias_name = match state.db.list_model_aliases().await {
        Ok(items) => items
            .into_iter()
            .find(|item| item.id == alias_id)
            .map(|item| item.name),
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.db.delete_model_alias(alias_id).await {
        Ok(()) => {
            if let Some(name) = alias_name
                && name != "*"
                && let Err(e) = state.db.delete_route_policy(&name).await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_model_alias_targets(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(alias_id) =
        parse_provider_id_with_prefix_and_suffix(path, "/api/v1/model-aliases/", "/targets")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid alias id");
    };
    match state.db.list_model_alias_targets(Some(alias_id)).await {
        Ok(items) => http::json(StatusCode::OK, &items),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct CreateAliasTargetReq {
    #[serde(alias = "providerId")]
    provider_id: i64,
    #[serde(alias = "upstreamModel")]
    upstream_model: String,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

async fn create_model_alias_target(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(alias_id) =
        parse_provider_id_with_prefix_and_suffix(path, "/api/v1/model-aliases/", "/targets")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid alias id");
    };
    let (_, body, _raw) =
        match http::read_json_limited::<CreateAliasTargetReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    if body.upstream_model.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "upstream_model is empty");
    }
    match state
        .db
        .insert_model_alias_target(
            alias_id,
            body.provider_id,
            body.upstream_model.trim(),
            body.enabled.unwrap_or(true),
            body.priority.unwrap_or(100),
            body.weight.unwrap_or(1),
            util::now_ms(),
        )
        .await
    {
        Ok(id) => {
            if let Err(e) = state
                .db
                .sync_model_alias_to_route_policy(alias_id, None)
                .await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            crate::price_sync::reconcile_inventory_prices(&state).await;
            http::json(StatusCode::OK, &serde_json::json!({ "id": id }))
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct PatchAliasTargetReq {
    #[serde(alias = "providerId")]
    provider_id: Option<i64>,
    #[serde(alias = "upstreamModel")]
    upstream_model: Option<String>,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

async fn patch_model_alias_target(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(target_id) = parse_id_suffix(path, "/api/v1/model-alias-targets/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid target id");
    };
    let (_, patch, _raw) =
        match http::read_json_limited::<PatchAliasTargetReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    let targets = match state.db.list_model_alias_targets(None).await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(current) = targets.into_iter().find(|target| target.id == target_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "target not found");
    };
    let upstream_model = patch
        .upstream_model
        .unwrap_or(current.upstream_model)
        .trim()
        .to_string();
    if upstream_model.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "upstream_model is empty");
    }
    let alias_id = current.alias_id;
    match state
        .db
        .update_model_alias_target(
            target_id,
            patch.provider_id.unwrap_or(current.provider_id),
            &upstream_model,
            patch.enabled.unwrap_or(current.enabled),
            patch.priority.unwrap_or(current.priority),
            patch.weight.unwrap_or(current.weight),
            util::now_ms(),
        )
        .await
    {
        Ok(()) => {
            if let Err(e) = state
                .db
                .sync_model_alias_to_route_policy(alias_id, None)
                .await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            crate::price_sync::reconcile_inventory_prices(&state).await;
            http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_model_alias_target(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(target_id) = parse_id_suffix(path, "/api/v1/model-alias-targets/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid target id");
    };
    let alias_id = match state.db.list_model_alias_targets(None).await {
        Ok(items) => items
            .into_iter()
            .find(|target| target.id == target_id)
            .map(|target| target.alias_id),
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state.db.delete_model_alias_target(target_id).await {
        Ok(()) => {
            if let Some(alias_id) = alias_id
                && let Err(e) = state
                    .db
                    .sync_model_alias_to_route_policy(alias_id, None)
                    .await
            {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            state.caches.upstream.invalidate();
            state.affinity.clear();
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct PatchRuntimeSettingReq {
    key: String,
    value: Value,
}

async fn runtime_settings(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    match state.runtime_settings.views(&state.config, &state.db).await {
        Ok(settings) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "settings": settings,
                "updated_at_ms": util::now_ms()
            }),
        ),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn patch_runtime_setting(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _raw) = match http::read_json_limited::<PatchRuntimeSettingReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    let key = body.key.trim();
    if key.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "key is empty");
    }

    match state
        .runtime_settings
        .update(&state.db, key, body.value, util::now_ms())
        .await
    {
        Ok(()) => http::json(StatusCode::OK, &serde_json::json!({ "ok": true })),
        Err(message) if message == "unknown setting" => {
            http::json_error(StatusCode::NOT_FOUND, message)
        }
        Err(message) if message == "setting requires restart" => {
            http::json_error(StatusCode::CONFLICT, message)
        }
        Err(message) => http::json_error(StatusCode::BAD_REQUEST, message),
    }
}

async fn runtime_settings_env_preview(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let runtime = state.runtime_settings.snapshot();
    let payload = serde_json::json!({
        "profile": "low_memory",
        "hot_settings": [
            {
                "key": "inject_include_usage",
                "label": "返回用量",
                "value": runtime.inject_include_usage,
            },
            {
                "key": "endpoint_selector_strategy",
                "label": "节点分配",
                "value": format!("{:?}", runtime.endpoint_selector_strategy).to_ascii_lowercase(),
            },
            {
                "key": "usage_capture_bytes",
                "label": "用量采样",
                "value": runtime.usage_capture_bytes,
            },
            {
                "key": "usage_capture_tail_bytes",
                "label": "尾部采样",
                "value": runtime.usage_capture_tail_bytes,
            },
            {
                "key": "request_log_retention_days",
                "label": "日志保留",
                "value": runtime.request_log_retention_days,
            },
            {
                "key": "stats_daily_retention_days",
                "label": "统计保留",
                "value": runtime.stats_daily_retention_days,
            }
        ],
        "restart_settings": [
            {
                "key": "db_max_connections",
                "label": "数据库连接",
                "current": state.config.db_max_connections,
                "recommended": 2,
            },
            {
                "key": "api_key_cache_max_entries",
                "label": "密钥缓存",
                "current": state.config.api_key_cache_max_entries,
                "recommended": 2048,
            },
            {
                "key": "max_request_bytes",
                "label": "请求大小",
                "current": state.config.max_request_bytes,
                "recommended": 4 * 1024 * 1024,
            },
            {
                "key": "log_queue_capacity",
                "label": "日志队列",
                "current": state.config.log_queue_capacity,
                "recommended": 256,
            },
            {
                "key": "stats_flush_interval_ms",
                "label": "统计刷新",
                "current": state.config.stats_flush_interval.as_millis() as u64,
                "recommended": 5000,
            }
        ]
    });
    http::json(StatusCode::OK, &payload)
}

#[derive(Debug, Deserialize)]
struct PatchGatewayModelReq {
    model_name: String,
    enabled: bool,
}

async fn patch_gateway_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, patch, _raw) =
        match http::read_json_limited::<PatchGatewayModelReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };

    if patch.model_name.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "model_name is empty");
    }

    if let Err(e) = state
        .db
        .upsert_gateway_model_policy(patch.model_name.trim(), patch.enabled, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

#[derive(Debug, Deserialize)]
struct ProviderGroupReq {
    name: String,
}

fn normalize_provider_group_name(value: &str) -> Result<(String, String), &'static str> {
    let name = value.trim();
    if name.is_empty() {
        return Err("group name is empty");
    }
    if name.chars().count() > 64 {
        return Err("group name must be at most 64 characters");
    }
    let normalized = name.to_lowercase();
    if normalized == "default" {
        return Err("default group is reserved");
    }
    Ok((name.to_string(), normalized))
}

fn validate_provider_group_ids(
    group_ids: &[i64],
    available: &[crate::types::ProviderGroup],
) -> Result<(), &'static str> {
    if group_ids.is_empty() {
        return Err("at least one provider group is required");
    }
    let mut unique = std::collections::HashSet::with_capacity(group_ids.len());
    for group_id in group_ids {
        if !unique.insert(*group_id) {
            return Err("provider group ids must be unique");
        }
        if !available.iter().any(|group| group.id == *group_id) {
            return Err("provider group not found");
        }
    }
    Ok(())
}

fn default_provider_group_id(groups: &[crate::types::ProviderGroup]) -> Option<i64> {
    groups
        .iter()
        .find(|group| group.is_default)
        .map(|group| group.id)
}

async fn list_provider_groups(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    match state.db.list_provider_groups().await {
        Ok(groups) => http::json(StatusCode::OK, &groups),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn create_provider_group(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _) = match http::read_json_limited::<ProviderGroupReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let (name, normalized_name) = match normalize_provider_group_name(&body.name) {
        Ok(value) => value,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };
    let groups = match state.db.list_provider_groups().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if groups
        .iter()
        .any(|group| group.normalized_name == normalized_name)
    {
        return http::json_error(StatusCode::CONFLICT, "provider group already exists");
    }
    match state
        .db
        .insert_provider_group(&name, &normalized_name, util::now_ms())
        .await
    {
        Ok(id) => http::json(StatusCode::OK, &serde_json::json!({ "id": id })),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn update_provider_group(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(group_id) = parse_id_suffix(req.uri().path(), "/api/v1/provider-groups/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider group id");
    };
    let (_, body, _) = match http::read_json_limited::<ProviderGroupReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let (name, normalized_name) = match normalize_provider_group_name(&body.name) {
        Ok(value) => value,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };
    let groups = match state.db.list_provider_groups().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(current) = groups.iter().find(|group| group.id == group_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider group not found");
    };
    if current.is_default {
        return http::json_error(StatusCode::CONFLICT, "default group cannot be renamed");
    }
    if groups
        .iter()
        .any(|group| group.id != group_id && group.normalized_name == normalized_name)
    {
        return http::json_error(StatusCode::CONFLICT, "provider group already exists");
    }
    match state
        .db
        .update_provider_group(group_id, &name, &normalized_name, util::now_ms())
        .await
    {
        Ok(true) => {
            state.caches.upstream.invalidate();
            state.caches.api_keys.invalidate_all();
            http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
        }
        Ok(false) => http::json_error(StatusCode::NOT_FOUND, "provider group not found"),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn delete_provider_group(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(group_id) = parse_id_suffix(req.uri().path(), "/api/v1/provider-groups/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider group id");
    };
    let groups = match state.db.list_provider_groups().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(current) = groups.iter().find(|group| group.id == group_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider group not found");
    };
    if current.is_default {
        return http::json_error(StatusCode::CONFLICT, "default group cannot be deleted");
    }
    if current.provider_count > 0 || current.api_key_count > 0 {
        return http::json(
            StatusCode::CONFLICT,
            &serde_json::json!({
                "error": "provider group is still assigned",
                "provider_count": current.provider_count,
                "api_key_count": current.api_key_count,
            }),
        );
    }
    match state.db.delete_provider_group(group_id).await {
        Ok(true) => http::empty(StatusCode::NO_CONTENT),
        Ok(false) => http::json_error(StatusCode::CONFLICT, "provider group cannot be deleted"),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct CreateApiKeyReq {
    name: String,
    enabled: Option<bool>,
    usage_limit: Option<crate::api_key_usage::ApiKeyLimit>,
    policy_limits: Option<crate::api_key_usage::ApiKeyPolicyLimits>,
    #[serde(alias = "expiresAtMs")]
    expires_at_ms: Option<i64>,
    #[serde(alias = "logEnabled")]
    log_enabled: Option<bool>,
    #[serde(default, alias = "providerGroupIds")]
    provider_group_ids: Option<Vec<i64>>,
    allowed_provider_ids: Option<Vec<i64>>,
}

async fn list_api_keys(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let now_ms = util::now_ms();
    match tokio::try_join!(
        state.db.list_api_keys(),
        state.db.list_api_key_usage(),
        state.db.list_all_api_key_window_spend(now_ms),
    ) {
        Ok((items, usage, window_spend)) => http::json(
            StatusCode::OK,
            &items
                .iter()
                .map(|key| {
                    api_key_to_json(
                        key,
                        usage.get(&key.id).copied().unwrap_or_default(),
                        window_spend.get(&key.id).copied().unwrap_or_default(),
                    )
                })
                .collect::<Vec<_>>(),
        ),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

pub(crate) struct MintApiKeyParams {
    pub name: String,
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
    pub log_enabled: bool,
    pub usage_limit: Option<crate::api_key_usage::ApiKeyLimit>,
    pub policy_limits: Option<crate::api_key_usage::ApiKeyPolicyLimits>,
    pub provider_group_ids: Option<Vec<i64>>,
    pub allowed_provider_ids: Option<Vec<i64>>,
}

pub(crate) struct MintedApiKey {
    pub id: i64,
    pub api_key: String,
    pub name: String,
    pub enabled: bool,
    pub expires_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub usage_limit: Option<crate::api_key_usage::ApiKeyLimit>,
    pub log_enabled: bool,
    pub provider_groups: Vec<Value>,
}

pub(crate) async fn mint_api_key(
    state: &SharedState,
    params: MintApiKeyParams,
) -> Result<MintedApiKey, Box<HttpResponse>> {
    let trimmed_name = params.name.trim().to_string();
    if trimmed_name.is_empty() {
        return Err(Box::new(http::json_error(
            StatusCode::BAD_REQUEST,
            "name is empty",
        )));
    }
    if params.usage_limit.is_some_and(|limit| !limit.is_positive()) {
        return Err(Box::new(http::json_error(
            StatusCode::BAD_REQUEST,
            "usage limit must be greater than zero",
        )));
    }
    if let Some(policy) = params.policy_limits
        && let Err(message) = policy.validate()
    {
        return Err(Box::new(http::json_error(StatusCode::BAD_REQUEST, message)));
    }
    if params.allowed_provider_ids.is_some() && params.provider_group_ids.is_some() {
        return Err(Box::new(http::json_error(
            StatusCode::CONFLICT,
            "choose direct upstream authorization or legacy groups",
        )));
    }
    if let Some(ids) = params.allowed_provider_ids.as_deref() {
        validate_allowed_upstreams(state, ids).await?;
    }
    let available_groups = state.db.list_provider_groups().await.map_err(|error| {
        Box::new(http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            error.to_string(),
        ))
    })?;
    let provider_group_ids = match params.provider_group_ids {
        Some(value) => value,
        None => match default_provider_group_id(&available_groups) {
            Some(group_id) => vec![group_id],
            None => {
                return Err(Box::new(http::json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "default provider group is missing",
                )));
            }
        },
    };
    if let Err(message) = validate_provider_group_ids(&provider_group_ids, &available_groups) {
        return Err(Box::new(http::json_error(StatusCode::BAD_REQUEST, message)));
    }

    // Generate plaintext key, store only hash.
    let api_key_plaintext = generate_api_key_plaintext();
    let key_hash = crate::crypto::hash_api_key(&state.config.master_key, &api_key_plaintext);

    let now_ms = util::now_ms();
    let id = state
        .db
        .insert_api_key(
            &key_hash,
            &crate::db::ApiKeySettings {
                name: &trimmed_name,
                enabled: params.enabled,
                expires_at_ms: params.expires_at_ms,
                log_enabled: params.log_enabled,
                usage_limit: Some(params.usage_limit),
            },
            now_ms,
        )
        .await
        .map_err(|e| {
            Box::new(http::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ))
        })?;

    if let Err(error) = state
        .db
        .replace_api_key_provider_groups(id, &provider_group_ids, now_ms)
        .await
    {
        let _ = state.db.delete_api_key(id).await;
        return Err(Box::new(http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            error.to_string(),
        )));
    }

    if let Some(ids) = params.allowed_provider_ids.as_deref()
        && let Err(e) = state.db.replace_allowed_providers(id, ids).await
    {
        let _ = state.db.delete_api_key(id).await;
        return Err(Box::new(http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            e.to_string(),
        )));
    }
    if let Some(policy) = params.policy_limits
        && !policy.is_empty()
        && let Err(e) = state.db.save_api_key_policy(id, &policy).await
    {
        let _ = state.db.delete_api_key(id).await;
        return Err(Box::new(http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            e.to_string(),
        )));
    }
    state.caches.api_keys.invalidate_all();

    let provider_groups = available_groups
        .iter()
        .filter(|group| provider_group_ids.contains(&group.id))
        .map(|group| serde_json::json!({ "id": group.id, "name": group.name }))
        .collect::<Vec<_>>();

    Ok(MintedApiKey {
        id,
        api_key: api_key_plaintext,
        name: trimmed_name,
        enabled: params.enabled,
        expires_at_ms: params.expires_at_ms,
        created_at_ms: now_ms,
        usage_limit: params.usage_limit,
        log_enabled: params.log_enabled,
        provider_groups,
    })
}

async fn create_api_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _raw) =
        match http::read_json_limited::<CreateApiKeyReq>(req, state.config.max_request_bytes).await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };

    let minted = match mint_api_key(
        &state,
        MintApiKeyParams {
            name: body.name,
            enabled: body.enabled.unwrap_or(true),
            expires_at_ms: body.expires_at_ms,
            log_enabled: body.log_enabled.unwrap_or(false),
            usage_limit: body.usage_limit,
            policy_limits: body.policy_limits,
            provider_group_ids: body.provider_group_ids,
            allowed_provider_ids: body.allowed_provider_ids,
        },
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    let resp = serde_json::json!({
        "id": minted.id,
        "api_key": minted.api_key,
        "name": minted.name,
        "enabled": minted.enabled,
        "expires_at_ms": minted.expires_at_ms,
        "created_at_ms": minted.created_at_ms,
        "usage_limit": minted.usage_limit,
        "log_enabled": minted.log_enabled,
        "provider_groups": minted.provider_groups
    });
    http::json(StatusCode::OK, &resp)
}

#[derive(Debug, Deserialize)]
struct PatchApiKeyReq {
    name: Option<String>,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    usage_limit: Option<Option<crate::api_key_usage::ApiKeyLimit>>,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    policy_limits: Option<Option<crate::api_key_usage::ApiKeyPolicyLimits>>,
    #[serde(
        default,
        alias = "expiresAtMs",
        deserialize_with = "deserialize_present_option"
    )]
    expires_at_ms: Option<Option<i64>>,
    #[serde(alias = "logEnabled")]
    log_enabled: Option<bool>,
    #[serde(alias = "providerGroupIds")]
    provider_group_ids: Option<Vec<i64>>,
    allowed_provider_ids: Option<Vec<i64>>,
}

async fn update_api_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(id) = parse_id_suffix(path, "/api/v1/api-keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid api key id");
    };

    let (_, patch, _raw) = match http::read_json_limited::<PatchApiKeyReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    let Some(current) = (match state.db.find_api_key_by_id(id).await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }) else {
        return http::json_error(StatusCode::NOT_FOUND, "api key not found");
    };

    if patch.provider_group_ids.is_some() {
        match state.db.authorization_is_direct(id).await {
            Ok(true) => {
                return http::json_error(
                    StatusCode::CONFLICT,
                    "authorization migrated: edit allowed_provider_ids",
                );
            }
            Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            _ => {}
        }
        if patch.allowed_provider_ids.is_some() {
            return http::json_error(StatusCode::CONFLICT, "conflicting authorization fields");
        }
    }
    if let Some(ids) = patch.allowed_provider_ids.as_deref()
        && let Err(e) = validate_allowed_upstreams(&state, ids).await
    {
        return *e;
    }
    let new_name = patch.name.as_deref().unwrap_or(&current.name);
    if new_name.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
    }
    if patch
        .usage_limit
        .flatten()
        .is_some_and(|limit| !limit.is_positive())
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "usage limit must be greater than zero",
        );
    }
    if let Some(Some(policy)) = patch.policy_limits
        && let Err(message) = policy.validate()
    {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }
    let new_enabled = patch.enabled.unwrap_or(current.enabled);
    let new_expires = patch.expires_at_ms.unwrap_or(current.expires_at_ms);
    let new_log_enabled = patch.log_enabled.unwrap_or(current.log_enabled);
    let available_groups = match state.db.list_provider_groups().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if let Some(group_ids) = patch.provider_group_ids.as_deref()
        && let Err(message) = validate_provider_group_ids(group_ids, &available_groups)
    {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }

    let now_ms = util::now_ms();
    if let Err(e) = state
        .db
        .update_api_key(
            id,
            &crate::db::ApiKeySettings {
                name: new_name.trim(),
                enabled: new_enabled,
                expires_at_ms: new_expires,
                log_enabled: new_log_enabled,
                usage_limit: patch.usage_limit,
            },
            now_ms,
        )
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    if let Some(group_ids) = patch.provider_group_ids
        && let Err(error) = state
            .db
            .replace_api_key_provider_groups(id, &group_ids, now_ms)
            .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }

    if let Some(ids) = patch.allowed_provider_ids.as_deref()
        && let Err(e) = state.db.replace_allowed_providers(id, ids).await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Some(policy_patch) = patch.policy_limits {
        let next_policy = policy_patch.unwrap_or_default();
        if let Err(e) = state.db.save_api_key_policy(id, &next_policy).await {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }
    state.caches.api_keys.invalidate_all();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_api_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(id) = parse_id_suffix(path, "/api/v1/api-keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid api key id");
    };

    let Some(_) = (match state.db.find_api_key_by_id(id).await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }) else {
        return http::json_error(StatusCode::NOT_FOUND, "api key not found");
    };

    if let Err(e) = state.db.delete_api_key(id).await {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    state.caches.api_keys.invalidate_all();
    http::empty(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ProviderGroupAssignmentReq {
    #[serde(alias = "groupId")]
    group_id: i64,
    #[serde(alias = "priorityOverride")]
    priority_override: Option<i32>,
}

#[derive(Clone)]
struct UpstreamApi;

#[derive(Debug, Deserialize)]
struct CreateProviderReq {
    max_retries: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    request_timeout_ms: Option<Option<u64>>,
    endpoint_failover: Option<bool>,
    #[serde(
        default,
        alias = "proxyUrl",
        deserialize_with = "deserialize_present_option"
    )]
    proxy_url: Option<Option<String>>,
    #[serde(
        default,
        alias = "costMultiplier",
        deserialize_with = "deserialize_present_option"
    )]
    cost_multiplier: Option<Option<Value>>,
    #[serde(default)]
    endpoints: Vec<CreateEndpointReq>,
    #[serde(default)]
    keys: Vec<CreateKeyReq>,
    #[serde(default)]
    models: Option<Vec<String>>,
    name: String,
    #[serde(alias = "providerType")]
    provider_type: String,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
    #[serde(alias = "supportsIncludeUsage")]
    supports_include_usage: Option<bool>,
    #[serde(alias = "websocketEnabled")]
    websocket_enabled: Option<bool>,
    #[serde(default, alias = "betaFeatures")]
    beta_features: Vec<String>,
    #[serde(default, alias = "requestOverrides")]
    request_overrides: RequestOverrides,
    #[serde(alias = "keySelectionStrategy")]
    key_selection_strategy: Option<String>,
    #[serde(default)]
    groups: Option<Vec<ProviderGroupAssignmentReq>>,
    #[serde(alias = "maxAttempts")]
    max_attempts: Option<i32>,
    #[serde(alias = "maxConcurrency")]
    max_concurrency: Option<i32>,
    #[serde(alias = "circuitBreakerEnabled")]
    circuit_breaker_enabled: Option<bool>,
    #[serde(alias = "circuitBreakerFailureThreshold")]
    circuit_breaker_failure_threshold: Option<i32>,
    #[serde(alias = "circuitBreakerOpenMs")]
    circuit_breaker_open_ms: Option<i64>,
    #[serde(alias = "circuitBreakerHalfOpenSuccessThreshold")]
    circuit_breaker_half_open_success_threshold: Option<i32>,
}

fn validate_provider_routing(
    priority: Option<i32>,
    weight: Option<i32>,
) -> Result<(), &'static str> {
    if priority.is_some_and(|value| value < 0) {
        return Err("priority must be greater than or equal to 0");
    }
    if weight.is_some_and(|value| value < 1) {
        return Err("weight must be greater than or equal to 1");
    }
    Ok(())
}

fn validate_provider_resilience(
    max_attempts: i32,
    max_concurrency: Option<i32>,
    failure_threshold: i32,
    open_ms: i64,
    half_open_success_threshold: i32,
) -> Result<(), &'static str> {
    if !(1..=10).contains(&max_attempts) {
        return Err("max_attempts must be between 1 and 10");
    }
    if max_concurrency.is_some_and(|value| !(1..=100_000).contains(&value)) {
        return Err("max_concurrency must be null or between 1 and 100000");
    }
    if !(1..=100).contains(&failure_threshold) {
        return Err("circuit breaker failure threshold must be between 1 and 100");
    }
    if !(1_000..=86_400_000).contains(&open_ms) {
        return Err("circuit breaker open duration must be between 1000 and 86400000 ms");
    }
    if !(1..=20).contains(&half_open_success_threshold) {
        return Err("half-open success threshold must be between 1 and 20");
    }
    Ok(())
}

fn validate_provider_group_assignments(
    assignments: &[ProviderGroupAssignmentReq],
    available: &[crate::types::ProviderGroup],
) -> Result<(), &'static str> {
    let group_ids = assignments
        .iter()
        .map(|assignment| assignment.group_id)
        .collect::<Vec<_>>();
    validate_provider_group_ids(&group_ids, available)?;
    if assignments
        .iter()
        .any(|assignment| assignment.priority_override.is_some_and(|value| value < 0))
    {
        return Err("group priority override must be greater than or equal to 0");
    }
    Ok(())
}

pub(super) fn provider_usage_value(
    usage_by_provider: &HashMap<i64, Value>,
    provider_id: i64,
) -> Value {
    usage_by_provider
        .get(&provider_id)
        .cloned()
        .unwrap_or_else(|| {
            serde_json::json!({
                "request_count": 0,
                "input_tokens": 0,
                "output_tokens": 0,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0,
                "total_tokens": 0,
            })
        })
}

pub(super) async fn upstream_key_usage_totals(
    state: &SharedState,
    provider_id: i64,
) -> HashMap<i64, Value> {
    match tokio_time::timeout(
        std::time::Duration::from_secs(2),
        state
            .db
            .aggregate_stats_upstream_key_usage_totals(provider_id),
    )
    .await
    {
        Ok(Ok(rows)) => rows
            .into_iter()
            .map(|row| {
                (
                    row.upstream_key_id,
                    serde_json::json!({
                        "request_success": row.request_success,
                        "request_failed": row.request_failed,
                        "request_count": row.request_success.saturating_add(row.request_failed),
                        "total_tokens": row.total_tokens,
                        "last_used_ms": row.last_bucket_ms,
                    }),
                )
            })
            .collect::<HashMap<_, _>>(),
        Ok(Err(error)) => {
            log::warn!(
                "Failed to aggregate upstream key usage for provider {provider_id}: {error}"
            );
            HashMap::new()
        }
        Err(_) => {
            log::warn!("Upstream key usage aggregation timed out for provider {provider_id}");
            HashMap::new()
        }
    }
}

pub(super) fn mask_upstream_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.trim().chars().collect();
    if chars.len() >= 10 {
        let prefix: String = chars[..4].iter().collect();
        let suffix: String = chars[chars.len() - 4..].iter().collect();
        format!("{prefix}••••{suffix}")
    } else if chars.len() >= 6 {
        let suffix: String = chars[chars.len() - 3..].iter().collect();
        format!("••••{suffix}")
    } else {
        "••••".to_string()
    }
}

pub(super) async fn provider_usage_totals(state: &SharedState) -> HashMap<i64, Value> {
    match tokio_time::timeout(
        std::time::Duration::from_secs(2),
        state
            .caches
            .query
            .get_or_load_provider_usage_totals(&state.db),
    )
    .await
    {
        Ok(Ok(map)) => (*map).clone(),
        Ok(Err(error)) => {
            log::warn!("Failed to aggregate provider lifetime usage: {error}");
            HashMap::new()
        }
        Err(_) => {
            log::warn!("Provider lifetime usage aggregation timed out");
            HashMap::new()
        }
    }
}

async fn list_providers(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(items) => items,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };

    let now_ms = util::now_ms();
    let affinity_counts = state.affinity.binding_counts_by_provider(now_ms);
    let usage_by_provider = provider_usage_totals(&state).await;
    let out = snap
        .providers
        .iter()
        .map(|provider| {
            let endpoints = snap
                .endpoints_by_provider
                .get(&provider.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let keys = snap
                .keys_by_provider
                .get(&provider.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let health = summarize_provider_health(
                endpoints,
                keys,
                &state.endpoint_health,
                &state.upstream_key_health,
                now_ms,
            );
            let runtime = state.provider_runtime.snapshot(provider, now_ms);
            let mut value = provider_to_json(
                provider,
                snap.groups_by_provider
                    .get(&provider.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                health,
                runtime,
                affinity_counts
                    .get(&provider.id)
                    .copied()
                    .unwrap_or_default(),
            );
            value["routing_availability"] = serde_json::json!(
                crate::routing_availability::provider(&state, &snap, provider)
            );
            value["usage"] = provider_usage_value(&usage_by_provider, provider.id);
            value
        })
        .collect::<Vec<_>>();

    http::json(StatusCode::OK, &out)
}

async fn create_provider(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let modern = req.extensions().get::<UpstreamApi>().is_some();
    let (_, body, _raw) =
        match http::read_json_limited::<CreateProviderReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    if modern
        && (body.priority.is_some()
            || body.weight.is_some()
            || body.groups.is_some()
            || body.key_selection_strategy.as_deref() == Some("weighted"))
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "upstream scheduling belongs to model routes; weighted keys are legacy-only",
        );
    }
    if body.key_selection_strategy.as_deref() == Some("weighted") {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "weighted keys are read-only legacy configuration",
        );
    }
    if body
        .groups
        .as_ref()
        .is_some_and(|g| g.iter().any(|g| g.priority_override.is_some()))
    {
        return http::json_error(
            StatusCode::CONFLICT,
            "group priority overrides removed; use model routes",
        );
    }
    if body.name.trim().is_empty() || body.provider_type.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "name/provider_type is empty");
    }
    if !is_valid_provider_type(body.provider_type.trim()) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider_type");
    }
    if body.max_retries.is_some_and(|n| !(0..=2).contains(&n))
        || body
            .request_timeout_ms
            .flatten()
            .is_some_and(|n| !(1..=3_600_000).contains(&n))
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "invalid retries or request timeout",
        );
    }
    let enabled = body.enabled.unwrap_or(true);
    let priority = body.priority.unwrap_or(100);
    let weight = body.weight.unwrap_or(1);
    if let Err(message) = validate_provider_routing(Some(priority), Some(weight)) {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }
    if let Err(message) = body.request_overrides.validate() {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }
    let supports_include_usage = body.supports_include_usage.unwrap_or(true);
    let is_codex_oauth = body.provider_type.trim() == crate::codex_oauth::PROVIDER_TYPE;
    let websocket_enabled = body.websocket_enabled.unwrap_or(is_codex_oauth);
    let mut beta_features = normalize_beta_features(body.beta_features);
    if is_codex_oauth
        && !beta_features
            .iter()
            .any(|feature| feature == BETA_FEATURE_RESPONSES_HTTP_TO_WS)
    {
        beta_features.push(BETA_FEATURE_RESPONSES_HTTP_TO_WS.to_string());
    }
    let key_selection_strategy = body
        .key_selection_strategy
        .as_deref()
        .unwrap_or("round_robin")
        .trim();
    if !is_valid_key_selection_strategy(key_selection_strategy) {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key_selection_strategy");
    }
    let max_attempts = body
        .max_retries
        .map(|n| n.saturating_add(1))
        .or(body.max_attempts)
        .unwrap_or(2);
    let max_concurrency = body.max_concurrency;
    let circuit_breaker_enabled = body.circuit_breaker_enabled.unwrap_or(true);
    let circuit_breaker_failure_threshold = body.circuit_breaker_failure_threshold.unwrap_or(3);
    let circuit_breaker_open_ms = body.circuit_breaker_open_ms.unwrap_or(30_000);
    let circuit_breaker_half_open_success_threshold = body
        .circuit_breaker_half_open_success_threshold
        .unwrap_or(2);
    if let Err(message) = validate_provider_resilience(
        max_attempts,
        max_concurrency,
        circuit_breaker_failure_threshold,
        circuit_breaker_open_ms,
        circuit_breaker_half_open_success_threshold,
    ) {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }
    let available_groups = match state.db.list_provider_groups().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let group_assignments = match body.groups {
        Some(value) => value,
        None => match default_provider_group_id(&available_groups) {
            Some(group_id) => vec![ProviderGroupAssignmentReq {
                group_id,
                priority_override: None,
            }],
            None => {
                return http::json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "default provider group is missing",
                );
            }
        },
    };
    if let Err(message) = validate_provider_group_assignments(&group_assignments, &available_groups)
    {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }

    if body.endpoints.len() > 100 || body.keys.len() > 100 {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "at most 100 endpoints and keys per creation",
        );
    }
    if is_codex_oauth && !body.keys.is_empty() {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "OAuth accounts must be added through OAuth login",
        );
    }
    let mut endpoints = Vec::new();
    for endpoint in body.endpoints {
        if endpoint.name.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "endpoint name is empty");
        }
        if let Err(message) = validate_provider_routing(endpoint.priority, endpoint.weight) {
            return http::json_error(StatusCode::BAD_REQUEST, message);
        }
        let base_url = match upstream_url::normalize_base_url(&endpoint.base_url) {
            Ok(value) => value,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        };
        endpoints.push(crate::types::UpstreamEndpoint {
            id: 0,
            provider_id: 0,
            name: endpoint.name.trim().into(),
            base_url,
            enabled: endpoint.enabled.unwrap_or(true),
            priority: endpoint.priority.unwrap_or(100),
            weight: endpoint.weight.unwrap_or(1),
        });
    }
    let mut keys = Vec::new();
    for key in body.keys {
        if key.name.trim().is_empty() || key.secret.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "key name/secret is empty");
        }
        if let Err(message) = validate_provider_routing(key.priority, key.weight) {
            return http::json_error(StatusCode::BAD_REQUEST, message);
        }
        keys.push(crate::types::UpstreamKey {
            id: 0,
            provider_id: 0,
            name: key.name.trim().into(),
            secret: key.secret.trim().into(),
            enabled: key.enabled.unwrap_or(true),
            priority: key.priority.unwrap_or(100),
            weight: key.weight.unwrap_or(1),
        });
    }
    let proxy_url = match body.proxy_url.flatten() {
        Some(raw) => match crate::upstream::validate_proxy_url(&raw) {
            Ok(value) => value,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        },
        None => None,
    };
    let cost_multiplier = match body.cost_multiplier.flatten() {
        Some(raw) => match parse_cost_multiplier_value(&raw) {
            Ok(value) => value,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        },
        None => None,
    };
    let provider = crate::types::UpstreamProvider {
        request_timeout_ms: body.request_timeout_ms.flatten(),
        endpoint_failover: body.endpoint_failover.unwrap_or(true),
        proxy_url,
        cost_multiplier,
        id: 0,
        name: body.name.trim().into(),
        provider_type: body.provider_type.trim().into(),
        enabled,
        priority,
        weight,
        supports_include_usage,
        websocket_enabled,
        beta_features,
        request_overrides: body.request_overrides,
        key_selection_strategy: key_selection_strategy.into(),
        max_attempts,
        max_concurrency,
        circuit_breaker_enabled,
        circuit_breaker_failure_threshold,
        circuit_breaker_open_ms,
        circuit_breaker_half_open_success_threshold,
    };
    let groups = group_assignments
        .iter()
        .map(|item| (item.group_id, item.priority_override))
        .collect::<Vec<_>>();
    let bundle = crate::db::ProviderBundle {
        legacy_route_weighted: !modern,
        provider: &provider,
        groups: &groups,
        endpoints: &endpoints,
        keys: &keys,
    };
    let initial_models = body.models.map(normalize_model_id_list);
    let now_ms = util::now_ms();
    match state
        .db
        .insert_provider_bundle(bundle, &state.config.master_key, now_ms)
        .await
    {
        Ok(created) => {
            if let Some(selected_models) = initial_models.filter(|items| !items.is_empty()) {
                if let Err(error) = state
                    .db
                    .add_provider_models(created.id, &selected_models, now_ms)
                    .await
                {
                    return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
                }
                let _ = state.db.record_model_sync(created.id, now_ms, 200).await;
                state.caches.api_keys.invalidate_all();
                state.caches.upstream.invalidate();
                crate::price_sync::reconcile_inventory_prices(&state).await;
            } else {
                state.caches.api_keys.invalidate_all();
                state.caches.upstream.invalidate();
            }
            http::json(StatusCode::OK, &created)
        }
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct PatchProviderReq {
    max_retries: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    request_timeout_ms: Option<Option<u64>>,
    endpoint_failover: Option<bool>,
    #[serde(
        default,
        alias = "proxyUrl",
        deserialize_with = "deserialize_present_option"
    )]
    proxy_url: Option<Option<String>>,
    #[serde(
        default,
        alias = "costMultiplier",
        deserialize_with = "deserialize_present_option"
    )]
    cost_multiplier: Option<Option<Value>>,
    name: Option<String>,
    #[serde(alias = "providerType")]
    provider_type: Option<String>,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
    #[serde(alias = "supportsIncludeUsage")]
    supports_include_usage: Option<bool>,
    #[serde(alias = "websocketEnabled")]
    websocket_enabled: Option<bool>,
    #[serde(default, alias = "betaFeatures")]
    beta_features: Option<Vec<String>>,
    #[serde(default, alias = "requestOverrides")]
    request_overrides: Option<RequestOverrides>,
    #[serde(alias = "keySelectionStrategy")]
    key_selection_strategy: Option<String>,
    groups: Option<Vec<ProviderGroupAssignmentReq>>,
    #[serde(alias = "maxAttempts")]
    max_attempts: Option<i32>,
    #[serde(
        default,
        alias = "maxConcurrency",
        deserialize_with = "deserialize_present_option"
    )]
    max_concurrency: Option<Option<i32>>,
    #[serde(alias = "circuitBreakerEnabled")]
    circuit_breaker_enabled: Option<bool>,
    #[serde(alias = "circuitBreakerFailureThreshold")]
    circuit_breaker_failure_threshold: Option<i32>,
    #[serde(alias = "circuitBreakerOpenMs")]
    circuit_breaker_open_ms: Option<i64>,
    #[serde(alias = "circuitBreakerHalfOpenSuccessThreshold")]
    circuit_breaker_half_open_success_threshold: Option<i32>,
}

async fn update_provider(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let modern = req.extensions().get::<UpstreamApi>().is_some();
    let path = req.uri().path();
    let Some(provider_id) = parse_id_suffix(path, "/api/v1/providers/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };

    let (_, patch, _raw) = match http::read_json_limited::<PatchProviderReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    if modern && (patch.priority.is_some() || patch.weight.is_some() || patch.groups.is_some()) {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "upstream scheduling belongs to model routes",
        );
    }
    if patch
        .groups
        .as_ref()
        .is_some_and(|g| g.iter().any(|g| g.priority_override.is_some()))
    {
        return http::json_error(
            StatusCode::CONFLICT,
            "group priority overrides have been removed; use model routes",
        );
    }
    if patch.max_retries.is_some_and(|n| !(0..=2).contains(&n))
        || patch
            .request_timeout_ms
            .flatten()
            .is_some_and(|n| !(1..=3_600_000).contains(&n))
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "invalid retries or request timeout",
        );
    }
    if let Err(message) = validate_provider_routing(patch.priority, patch.weight) {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }

    let providers = match state.db.list_upstream_providers().await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(mut current) = providers.into_iter().find(|p| p.id == provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };

    if patch.key_selection_strategy.as_deref() == Some("weighted")
        && current.key_selection_strategy != "weighted"
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "weighted keys are read-only legacy configuration",
        );
    }
    if let Some(name) = patch.name {
        if name.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
        }
        current.name = name.trim().to_string();
    }
    if let Some(t) = patch.provider_type {
        if t.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "provider_type is empty");
        }
        if !is_valid_provider_type(t.trim()) {
            return http::json_error(StatusCode::BAD_REQUEST, "invalid provider_type");
        }
        current.provider_type = t.trim().to_string();
    }
    if let Some(v) = patch.enabled {
        current.enabled = v;
    }
    if let Some(v) = patch.priority {
        current.priority = v;
    }
    if let Some(v) = patch.weight {
        current.weight = v;
    }
    if let Some(v) = patch.supports_include_usage {
        current.supports_include_usage = v;
    }
    if let Some(v) = patch.websocket_enabled {
        current.websocket_enabled = v;
    }
    if let Some(v) = patch.beta_features {
        current.beta_features = normalize_beta_features(v);
    }
    if let Some(value) = patch.request_overrides {
        if let Err(message) = value.validate() {
            return http::json_error(StatusCode::BAD_REQUEST, message);
        }
        current.request_overrides = value;
    }
    let mut key_strategy_changed = false;
    if let Some(v) = patch.key_selection_strategy {
        let value = v.trim();
        if !is_valid_key_selection_strategy(value) {
            return http::json_error(StatusCode::BAD_REQUEST, "invalid key_selection_strategy");
        }
        key_strategy_changed = current.key_selection_strategy != value;
        current.key_selection_strategy = value.to_string();
    }
    if let Some(value) = patch.max_retries.map(|n| n + 1).or(patch.max_attempts) {
        current.max_attempts = value;
    }
    if let Some(value) = patch.max_concurrency {
        current.max_concurrency = value;
    }
    if let Some(value) = patch.circuit_breaker_enabled {
        current.circuit_breaker_enabled = value;
    }
    if let Some(value) = patch.circuit_breaker_failure_threshold {
        current.circuit_breaker_failure_threshold = value;
    }
    if let Some(value) = patch.circuit_breaker_open_ms {
        current.circuit_breaker_open_ms = value;
    }
    if let Some(value) = patch.circuit_breaker_half_open_success_threshold {
        current.circuit_breaker_half_open_success_threshold = value;
    }
    if let Err(message) = validate_provider_resilience(
        current.max_attempts,
        current.max_concurrency,
        current.circuit_breaker_failure_threshold,
        current.circuit_breaker_open_ms,
        current.circuit_breaker_half_open_success_threshold,
    ) {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }

    let available_groups = if patch.groups.is_some() {
        match state.db.list_provider_groups().await {
            Ok(value) => value,
            Err(error) => {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        }
    } else {
        Vec::new()
    };
    if let Some(assignments) = patch.groups.as_deref()
        && let Err(message) = validate_provider_group_assignments(assignments, &available_groups)
    {
        return http::json_error(StatusCode::BAD_REQUEST, message);
    }

    if let Err(e) = state
        .db
        .update_upstream_provider(&current, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if key_strategy_changed {
        state.affinity.purge_provider(provider_id);
    }
    if let Some(assignments) = patch.groups {
        let rows = assignments
            .iter()
            .map(|assignment| (assignment.group_id, assignment.priority_override))
            .collect::<Vec<_>>();
        if let Err(error) = state
            .db
            .replace_provider_group_memberships(provider_id, &rows, util::now_ms())
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    }
    if (patch.priority.is_some() || patch.weight.is_some())
        && let Err(e) = sync_legacy_provider_route(
            &state,
            provider_id,
            current.priority,
            current.weight,
            patch.weight.is_some(),
        )
        .await
    {
        return *e;
    }
    if patch.request_timeout_ms.is_some()
        || patch.endpoint_failover.is_some()
        || patch.proxy_url.is_some()
        || patch.cost_multiplier.is_some()
    {
        let options = match state.db.request_options(&state.config.master_key).await {
            Ok(v) => v,
            Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let mut next_opts = options.get(&provider_id).cloned().unwrap_or_default();
        if let Some(timeout) = patch.request_timeout_ms {
            next_opts.timeout_ms = timeout;
        }
        if let Some(failover) = patch.endpoint_failover {
            next_opts.endpoint_failover = failover;
        }
        if let Some(proxy_patch) = patch.proxy_url {
            next_opts.proxy_url = match proxy_patch {
                None => None,
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else if next_opts.proxy_url.as_deref().is_some_and(|existing| {
                        crate::upstream::mask_proxy_url(existing) == trimmed
                    }) {
                        next_opts.proxy_url.clone()
                    } else {
                        match crate::upstream::validate_proxy_url(trimmed) {
                            Ok(validated) => validated,
                            Err(message) => {
                                return http::json_error(StatusCode::BAD_REQUEST, message);
                            }
                        }
                    }
                }
            };
        }
        if let Some(mult_patch) = patch.cost_multiplier {
            next_opts.cost_multiplier = match mult_patch {
                None => None,
                Some(raw) => match parse_cost_multiplier_value(&raw) {
                    Ok(value) => value,
                    Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
                },
            };
        }
        if let Err(e) = state
            .db
            .save_request_options(&state.config.master_key, provider_id, &next_opts)
            .await
        {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }
    state.caches.api_keys.invalidate_all();
    if !current.enabled {
        state.affinity.purge_provider(provider_id);
        state.provider_runtime.purge_provider(provider_id);
    }
    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_provider(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };

    let key_ids = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .ok()
        .and_then(|snapshot| snapshot.keys_by_provider.get(&provider_id).cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|key| key.id)
        .collect::<Vec<_>>();
    match state.db.delete_upstream_provider(provider_id).await {
        Ok(true) => {
            state.caches.upstream.invalidate();
            state.caches.api_keys.invalidate_all();
            state.provider_runtime.purge_provider(provider_id);
            state.affinity.purge_provider(provider_id);
            for key_id in key_ids {
                state.quota.purge_key(key_id);
            }
            http::empty(StatusCode::NO_CONTENT)
        }
        Ok(false) => http::json_error(StatusCode::NOT_FOUND, "provider not found"),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn reset_provider_circuit(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) =
        parse_provider_id_with_prefix_and_suffix(path, "/api/v1/providers/", "/circuit/reset")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let providers = match state.db.list_upstream_providers().await {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if !providers.iter().any(|provider| provider.id == provider_id) {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    }
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(snap) => snap,
        Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    state.provider_runtime.reset(provider_id);
    for endpoint in snap
        .endpoints_by_provider
        .get(&provider_id)
        .into_iter()
        .flatten()
    {
        state.endpoint_health.reset(endpoint.id);
    }
    for key in snap
        .keys_by_provider
        .get(&provider_id)
        .into_iter()
        .flatten()
    {
        state.upstream_key_health.reset(key.id);
        let quota = state.quota.snapshot(key.id, util::now_ms());
        if let Some(until) = quota
            .cooldown_until_ms
            .into_iter()
            .chain(quota.blocked_until_ms())
            .max()
        {
            state.upstream_key_health.defer_until(key.id, until);
        }
    }
    state.metrics.record_provider_breaker_reset();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn reorder_provider_children(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let keys = req.uri().path().ends_with("/keys/order");
    let suffix = if keys {
        "/keys/order"
    } else {
        "/endpoints/order"
    };
    let Some(provider_id) = parse_provider_id_with_suffix(req.uri().path(), suffix) else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    #[derive(Deserialize)]
    struct Order {
        ids: Vec<i64>,
    }
    let (_, body, _) =
        match http::read_json_limited::<Order>(req, state.config.max_request_bytes).await {
            Ok(value) => value,
            Err(response) => return *response,
        };
    match state
        .db
        .reorder_provider_children(provider_id, keys, &body.ids, util::now_ms())
        .await
    {
        Ok(true) => {
            state.caches.upstream.invalidate();
            http::json(StatusCode::OK, &serde_json::json!({"ok": true}))
        }
        Ok(false) => http::json_error(
            StatusCode::CONFLICT,
            "configuration changed; refresh before reordering",
        ),
        Err(error) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct CreateEndpointReq {
    name: String,
    #[serde(alias = "baseUrl")]
    base_url: String,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

async fn list_provider_endpoints(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/endpoints") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    match state
        .db
        .list_upstream_endpoints_by_provider(provider_id)
        .await
    {
        Ok(items) => {
            let now_ms = util::now_ms();
            let out = items
                .iter()
                .map(|endpoint| {
                    endpoint_to_json(
                        endpoint,
                        state.endpoint_health.snapshot(endpoint.id, now_ms),
                    )
                })
                .collect::<Vec<_>>();
            http::json(StatusCode::OK, &out)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn create_provider_endpoint(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/endpoints") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let (_, body, _raw) =
        match http::read_json_limited::<CreateEndpointReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    if body.name.trim().is_empty() || body.base_url.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "name/base_url is empty");
    }
    let enabled = body.enabled.unwrap_or(true);
    let priority = body.priority.unwrap_or(100);
    let weight = body.weight.unwrap_or(1);
    let base_url = match upstream_url::normalize_base_url(&body.base_url) {
        Ok(base_url) => base_url,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };

    let now_ms = util::now_ms();
    let id = match state
        .db
        .insert_upstream_endpoint(
            provider_id,
            body.name.trim(),
            &base_url,
            enabled,
            priority,
            weight,
            now_ms,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "id": id }))
}

#[derive(Debug, Deserialize)]
struct PatchEndpointReq {
    name: Option<String>,
    #[serde(alias = "baseUrl")]
    base_url: Option<String>,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

async fn update_endpoint(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(endpoint_id) = parse_id_suffix(path, "/api/v1/endpoints/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid endpoint id");
    };

    let (_, patch, _raw) = match http::read_json_limited::<PatchEndpointReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    // Find endpoint by scanning list (admin path, OK).
    let endpoints = match state.db.list_upstream_endpoints().await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(mut current) = endpoints.into_iter().find(|e| e.id == endpoint_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "endpoint not found");
    };

    if let Some(name) = patch.name {
        if name.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
        }
        current.name = name.trim().to_string();
    }
    if let Some(b) = patch.base_url {
        if b.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "base_url is empty");
        }
        current.base_url = match upstream_url::normalize_base_url(&b) {
            Ok(base_url) => base_url,
            Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
        };
    }
    if let Some(v) = patch.enabled {
        current.enabled = v;
    }
    if let Some(v) = patch.priority {
        current.priority = v;
    }
    if let Some(v) = patch.weight {
        current.weight = v;
    }

    if let Err(e) = state
        .db
        .update_upstream_endpoint(&current, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_endpoint(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(endpoint_id) = parse_id_suffix(path, "/api/v1/endpoints/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid endpoint id");
    };

    match state.db.delete_upstream_endpoint(endpoint_id).await {
        Ok(()) => {
            state.caches.upstream.invalidate();
            state.affinity.purge_endpoint(endpoint_id);
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn test_endpoint(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(endpoint_id) = parse_id_suffix(path, "/api/v1/endpoints/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid endpoint id");
    };

    let endpoints = match state.db.list_upstream_endpoints().await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(endpoint) = endpoints
        .into_iter()
        .find(|endpoint| endpoint.id == endpoint_id)
    else {
        return http::json_error(StatusCode::NOT_FOUND, "endpoint not found");
    };

    // Probe the configured base URL directly. Many OpenAI-compatible upstreams do not expose /healthz.
    // Reachability matters more than "OK" response semantics here; 401/404 still prove the endpoint is alive.
    let url = match upstream_url::normalize_base_url(&endpoint.base_url) {
        Ok(url) => url,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };
    let uri: Uri = match url.parse() {
        Ok(uri) => uri,
        Err(_) => return http::json_error(StatusCode::BAD_REQUEST, "invalid endpoint url"),
    };

    let upstream_req = match Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Full::new(Bytes::new()))
    {
        Ok(req) => req,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let provider_proxy = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .ok()
        .and_then(|snap| {
            snap.providers
                .iter()
                .find(|p| p.id == endpoint.provider_id)
                .and_then(|p| p.proxy_url.clone())
        });
    let global_proxy = state.runtime_settings.outbound_proxy_url();
    let effective_proxy = crate::upstream::resolve_effective_proxy(
        provider_proxy.as_deref(),
        global_proxy.as_deref(),
    );

    match tokio_time::timeout(
        state.config.upstream_request_timeout,
        state
            .upstream
            .request_with_proxy(upstream_req, effective_proxy),
    )
    .await
    {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            let body_bytes = match tokio_time::timeout(
                std::time::Duration::from_secs(5),
                Limited::new(resp.into_body(), ADMIN_UPSTREAM_TEST_BODY_MAX_BYTES).collect(),
            )
            .await
            {
                Ok(Ok(collected)) => collected.to_bytes(),
                result => {
                    let message = match result {
                        Ok(Err(error)) => error.to_string(),
                        _ => "address responded; body read timed out".into(),
                    };
                    return http::json(
                        StatusCode::OK,
                        &serde_json::json!({
                            "ok": status < 500,
                            "status": status,
                            "url": url,
                            "message": message,
                        }),
                    );
                }
            };
            let body_text = String::from_utf8_lossy(&body_bytes).trim().to_string();
            http::json(
                StatusCode::OK,
                &serde_json::json!({
                    "ok": status < 500,
                    "status": status,
                    "url": url,
                    "message": if body_text.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(body_text) }
                }),
            )
        }
        Ok(Err(e)) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": serde_json::Value::Null,
                "url": url,
                "message": e.to_string()
            }),
        ),
        Err(_) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": serde_json::Value::Null,
                "url": url,
                "message": format!("timeout after {:?}", state.config.upstream_request_timeout)
            }),
        ),
    }
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct CreateKeyReq {
    #[serde(default)]
    name: String,
    secret: String,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct BatchKeyItemReq {
    #[serde(default)]
    name: Option<String>,
    secret: String,
    enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct BatchCreateKeysReq {
    items: Vec<BatchKeyItemReq>,
    #[serde(default)]
    name_prefix: Option<String>,
    #[serde(default = "default_true_bool")]
    skip_duplicates: bool,
}

#[derive(Debug, Default, Deserialize)]
struct TestKeyReq {
    endpoint_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct PatchKeyReq {
    name: Option<String>,
    secret: Option<String>,
    enabled: Option<bool>,
    priority: Option<i32>,
    weight: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct StartCodexOAuthSessionReq {
    replace_key_id: Option<i64>,
    flow: Option<crate::codex_oauth::CodexOAuthFlow>,
}

#[derive(Debug, Deserialize)]
struct SubmitCodexOAuthCallbackReq {
    redirect_url: String,
}

async fn start_codex_oauth_session(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(provider_id) =
        parse_provider_id_with_suffix(req.uri().path(), "/codex-oauth/sessions")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let (_, body, _raw) = match http::read_json_limited::<StartCodexOAuthSessionReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let providers = match state.db.list_upstream_providers().await {
        Ok(providers) => providers,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(provider) = providers.iter().find(|provider| provider.id == provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };
    if provider.provider_type != crate::codex_oauth::PROVIDER_TYPE {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "provider is not an OpenAI Codex OAuth provider",
        );
    }
    if let Some(key_id) = body.replace_key_id {
        let keys = match state
            .db
            .list_upstream_keys_meta_by_provider(provider_id)
            .await
        {
            Ok(keys) => keys,
            Err(error) => {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        };
        if !keys.iter().any(|key| key.id == key_id) {
            return http::json_error(StatusCode::NOT_FOUND, "replacement key not found");
        }
    }
    match state
        .codex_oauth
        .start_session(
            state.clone(),
            provider_id,
            body.replace_key_id,
            body.flow.unwrap_or_default(),
        )
        .await
    {
        Ok(view) => http::json(StatusCode::OK, &view),
        Err(error) => codex_oauth_error_response(error),
    }
}

async fn get_codex_oauth_session(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(session_id) = parse_codex_oauth_session_id(req.uri().path(), "") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid OAuth session id");
    };
    match state.codex_oauth.get_session(session_id).await {
        Some(view) => http::json(StatusCode::OK, &view),
        None => http::json_error(StatusCode::NOT_FOUND, "OAuth session not found"),
    }
}

async fn cancel_codex_oauth_session(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(session_id) = parse_codex_oauth_session_id(req.uri().path(), "") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid OAuth session id");
    };
    if state.codex_oauth.cancel_session(session_id).await {
        http::empty(StatusCode::NO_CONTENT)
    } else {
        http::json_error(StatusCode::NOT_FOUND, "OAuth session not found")
    }
}

async fn submit_codex_oauth_callback(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(session_id) = parse_codex_oauth_session_id(req.uri().path(), "/callback") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid OAuth callback path");
    };
    let session_id = session_id.to_string();
    let (_, body, _raw) = match http::read_json_limited::<SubmitCodexOAuthCallbackReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    match state
        .codex_oauth
        .submit_callback(state.clone(), &session_id, &body.redirect_url)
        .await
    {
        Ok(view) => http::json(StatusCode::ACCEPTED, &view),
        Err(error) => codex_oauth_error_response(error),
    }
}

fn parse_codex_oauth_session_id<'a>(path: &'a str, suffix: &str) -> Option<&'a str> {
    let value = path.strip_prefix("/api/v1/codex-oauth/sessions/")?;
    let session_id = value.strip_suffix(suffix)?;
    (!session_id.is_empty() && !session_id.contains('/')).then_some(session_id)
}

async fn refresh_codex_oauth_quota(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(key_id) = parse_provider_id_with_prefix_and_suffix(
        req.uri().path(),
        "/api/v1/keys/",
        "/codex-oauth/quota/refresh",
    ) else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };
    match state.codex_oauth.refresh_quota(&state, key_id).await {
        Ok(quota) => http::json(StatusCode::OK, &quota),
        Err(error) => codex_oauth_error_response(error),
    }
}

fn codex_oauth_error_response(error: crate::codex_oauth::CodexOAuthError) -> HttpResponse {
    http::json(
        error.http_status(),
        &serde_json::json!({
            "error": {
                "code": error.code,
                "message": error.message,
            }
        }),
    )
}

async fn list_provider_keys(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/keys") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let (items, providers, codex_accounts) = match tokio::try_join!(
        state.db.list_upstream_keys_meta_by_provider(provider_id),
        state.db.list_upstream_providers(),
        state
            .db
            .list_codex_oauth_account_views(&state.config.master_key, provider_id),
    ) {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(snap) => snap,
        Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let is_codex_oauth = providers.iter().any(|provider| {
        provider.id == provider_id && provider.provider_type == crate::codex_oauth::PROVIDER_TYPE
    });
    let usage_by_key = upstream_key_usage_totals(&state, provider_id).await;
    {
        let now_ms = util::now_ms();
        let out = items
            .iter()
            .map(|key| {
                let routing_key = snap
                    .keys_by_provider
                    .get(&provider_id)
                    .and_then(|keys| keys.iter().find(|item| item.id == key.id));
                let secret_masked = (!is_codex_oauth)
                    .then(|| routing_key.map(|item| mask_upstream_secret(&item.secret)))
                    .flatten();
                let mut value = upstream_key_to_json(
                    key,
                    state.upstream_key_health.snapshot(key.id, now_ms),
                    state.quota.snapshot(key.id, now_ms),
                    is_codex_oauth,
                    codex_accounts.get(&key.id),
                    secret_masked.as_deref(),
                    usage_by_key.get(&key.id),
                );
                if let (Some(provider), Some(routing_key)) = (
                    snap.providers
                        .iter()
                        .find(|provider| provider.id == provider_id),
                    routing_key,
                ) {
                    value["routing_availability"] =
                        serde_json::json!(crate::routing_availability::account(
                            &state,
                            &snap,
                            provider,
                            routing_key,
                            None,
                            false
                        ));
                } else {
                    value["routing_availability"] =
                        serde_json::json!({"available": false, "reason": "account_removed"});
                }
                value
            })
            .collect::<Vec<_>>();
        http::json(StatusCode::OK, &out)
    }
}

fn next_auto_key_name(
    existing_names: &mut std::collections::HashSet<String>,
    prefix: &str,
    counter: &mut usize,
) -> String {
    let prefix = prefix.trim();
    let base = if prefix.is_empty() { "Key" } else { prefix };
    loop {
        *counter += 1;
        let candidate = format!("{base} {}", *counter);
        if existing_names.insert(candidate.clone()) {
            return candidate;
        }
    }
}

async fn create_provider_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/keys") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let providers = match state.db.list_upstream_providers().await {
        Ok(providers) => providers,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(provider) = providers.iter().find(|provider| provider.id == provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };
    if provider.provider_type == crate::codex_oauth::PROVIDER_TYPE {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "Codex OAuth credentials can only be added through device login",
        );
    }
    let (_, body, _raw) =
        match http::read_json_limited::<CreateKeyReq>(req, state.config.max_request_bytes).await {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    if body.secret.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "secret is empty");
    }
    let name = if body.name.trim().is_empty() {
        let existing = match state
            .db
            .list_upstream_keys_meta_by_provider(provider_id)
            .await
        {
            Ok(items) => items,
            Err(error) => {
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        };
        let mut names = existing
            .into_iter()
            .map(|item| item.name)
            .collect::<std::collections::HashSet<_>>();
        let mut counter = names.len();
        next_auto_key_name(&mut names, "Key", &mut counter)
    } else {
        body.name.trim().to_string()
    };
    let enabled = body.enabled.unwrap_or(true);
    let priority = body.priority.unwrap_or(100);
    let weight = body.weight.unwrap_or(1);

    let now_ms = util::now_ms();
    let id = match state
        .db
        .insert_upstream_key(
            &state.config.master_key,
            provider_id,
            &name,
            body.secret.trim(),
            enabled,
            priority,
            weight,
            now_ms,
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    state.caches.upstream.invalidate();
    http::json(
        StatusCode::OK,
        &serde_json::json!({ "id": id, "name": name }),
    )
}

async fn batch_create_provider_keys(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    const MAX_BATCH_KEYS: usize = 200;
    let path = req.uri().path();
    let Some(provider_id) = parse_provider_id_with_suffix(path, "/keys/batch") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };
    let providers = match state.db.list_upstream_providers().await {
        Ok(providers) => providers,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(provider) = providers.iter().find(|provider| provider.id == provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };
    if provider.provider_type == crate::codex_oauth::PROVIDER_TYPE {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "Codex OAuth credentials can only be added through device login",
        );
    }
    let (_, body, _raw) =
        match http::read_json_limited::<BatchCreateKeysReq>(req, state.config.max_request_bytes)
            .await
        {
            Ok(v) => v,
            Err(resp) => return *resp,
        };
    if body.items.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "items is empty");
    }
    if body.items.len() > MAX_BATCH_KEYS {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            format!("too many keys in one batch (max {MAX_BATCH_KEYS})"),
        );
    }

    let existing_keys = match state.db.list_upstream_keys(&state.config.master_key).await {
        Ok(keys) => keys
            .into_iter()
            .filter(|k| k.provider_id == provider_id)
            .collect::<Vec<_>>(),
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let mut existing_secrets = existing_keys
        .iter()
        .map(|k| k.secret.trim().to_string())
        .collect::<std::collections::HashSet<_>>();
    let mut existing_names = existing_keys
        .iter()
        .map(|k| k.name.clone())
        .collect::<std::collections::HashSet<_>>();
    let next_priority_base = existing_keys
        .iter()
        .map(|k| k.priority)
        .max()
        .map_or(0, |max_p| max_p.saturating_add(10));
    let prefix = body.name_prefix.as_deref().unwrap_or("Key");
    let mut counter = existing_keys.len();

    let mut prepared = Vec::new();
    let mut skipped_duplicates = 0usize;
    let mut skipped_empty = 0usize;
    for item in body.items {
        let secret = item.secret.trim().to_string();
        if secret.is_empty() {
            skipped_empty += 1;
            continue;
        }
        if body.skip_duplicates && !existing_secrets.insert(secret.clone()) {
            skipped_duplicates += 1;
            continue;
        }
        let name = item
            .name
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| {
                existing_names.insert(v.to_string());
                v.to_string()
            })
            .unwrap_or_else(|| next_auto_key_name(&mut existing_names, prefix, &mut counter));
        prepared.push((name, secret, item.enabled.unwrap_or(true)));
    }
    if prepared.is_empty() && skipped_duplicates == 0 {
        return http::json_error(StatusCode::BAD_REQUEST, "no valid keys provided");
    }

    let now_ms = util::now_ms();
    let mut created_ids = Vec::with_capacity(prepared.len());
    for (idx, (name, secret, enabled)) in prepared.into_iter().enumerate() {
        let priority = next_priority_base.saturating_add((idx as i32).saturating_mul(10));
        match state
            .db
            .insert_upstream_key(
                &state.config.master_key,
                provider_id,
                &name,
                &secret,
                enabled,
                priority,
                1,
                now_ms,
            )
            .await
        {
            Ok(id) => created_ids.push(id),
            Err(error) => {
                if !created_ids.is_empty() {
                    state.caches.upstream.invalidate();
                }
                return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
            }
        }
    }
    if !created_ids.is_empty() {
        state.caches.upstream.invalidate();
    }
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "created_count": created_ids.len(),
            "skipped_duplicates": skipped_duplicates,
            "skipped_empty": skipped_empty,
            "created_ids": created_ids,
        }),
    )
}

fn summarize_probe_error(body: &[u8]) -> Option<String> {
    if let Ok(json) = serde_json::from_slice::<Value>(body)
        && let Some(msg) = json
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .or_else(|| json.get("message").and_then(Value::as_str))
            .or_else(|| json.get("detail").and_then(Value::as_str))
            .map(str::trim)
            .filter(|m| !m.is_empty())
    {
        return Some(msg.chars().take(240).collect());
    }
    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text.chars().take(240).collect())
    }
}

fn count_models_in_probe_body(body: &[u8], is_gemini: bool) -> Option<usize> {
    let json = serde_json::from_slice::<Value>(body).ok()?;
    if is_gemini {
        return json
            .get("models")
            .and_then(Value::as_array)
            .map(Vec::len)
            .or_else(|| json.get("data").and_then(Value::as_array).map(Vec::len));
    }
    json.get("data")
        .and_then(Value::as_array)
        .map(Vec::len)
        .or_else(|| json.get("models").and_then(Value::as_array).map(Vec::len))
}

async fn test_upstream_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path().to_string();
    let Some(key_id) = parse_provider_id_with_prefix_and_suffix(&path, "/api/v1/keys/", "/test")
    else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };
    let raw_body = match Limited::new(req.into_body(), state.config.max_request_bytes)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let test_req: TestKeyReq = if raw_body.is_empty() {
        TestKeyReq::default()
    } else {
        match serde_json::from_slice(&raw_body) {
            Ok(value) => value,
            Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error.to_string()),
        }
    };

    let (keys, providers, endpoints) = match tokio::try_join!(
        state.db.list_upstream_keys(&state.config.master_key),
        state.db.list_upstream_providers(),
        state.db.list_upstream_endpoints(),
    ) {
        Ok(value) => value,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let Some(key) = keys.into_iter().find(|item| item.id == key_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "key not found");
    };
    let Some(provider) = providers.into_iter().find(|p| p.id == key.provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };
    if provider.provider_type == crate::codex_oauth::PROVIDER_TYPE {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "use Codex OAuth quota refresh for OAuth accounts",
        );
    }

    let mut provider_endpoints = endpoints
        .into_iter()
        .filter(|e| e.provider_id == provider.id)
        .collect::<Vec<_>>();
    provider_endpoints.sort_by_key(|e| (!e.enabled, e.priority, e.id));
    let endpoint = if let Some(requested_id) = test_req.endpoint_id {
        match provider_endpoints
            .into_iter()
            .find(|e| e.id == requested_id)
        {
            Some(ep) => ep,
            None => return http::json_error(StatusCode::BAD_REQUEST, "endpoint not found"),
        }
    } else {
        match provider_endpoints.into_iter().next() {
            Some(ep) => ep,
            None => {
                return http::json_error(
                    StatusCode::BAD_REQUEST,
                    "provider has no configured endpoint",
                );
            }
        }
    };

    let is_anthropic = provider.provider_type == "anthropic";
    let is_gemini = provider.provider_type == crate::gemini::PROVIDER_TYPE;
    let uri = if is_gemini {
        upstream_url::build_upstream_uri_with_default_base(
            &endpoint.base_url,
            "/models",
            crate::gemini::DEFAULT_BASE_PATH,
        )
    } else {
        upstream_url::build_upstream_uri(&endpoint.base_url, "/models")
    };
    let uri = match uri {
        Ok(uri) => uri,
        Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
    };

    let mut builder = Request::builder().method(Method::GET).uri(uri);
    if is_anthropic {
        builder = builder.header("anthropic-version", crate::anthropic::VERSION);
    } else if !is_gemini {
        builder = builder.header("Authorization", format!("Bearer {}", key.secret));
    }
    let mut upstream_req = match builder.body(Full::new(Bytes::new())) {
        Ok(req) => req,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if is_anthropic {
        crate::anthropic::apply_upstream_auth(upstream_req.headers_mut(), &key.secret);
    } else if is_gemini {
        crate::gemini::apply_upstream_auth(upstream_req.headers_mut(), &key.secret);
    }
    if let Err(error) = provider.request_overrides.apply_headers_for_target(
        upstream_req.headers_mut(),
        RequestOverrideTarget::Models,
        &RequestOverrideContext::new(),
    ) {
        return http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to apply provider request header overrides: {error}"),
        );
    }

    let timeout = provider
        .request_timeout_ms
        .map(|ms| std::time::Duration::from_millis(ms.clamp(1_000, 15_000)))
        .unwrap_or_else(|| {
            state
                .config
                .upstream_request_timeout
                .min(std::time::Duration::from_secs(15))
        });
    let global_proxy = state.runtime_settings.outbound_proxy_url();
    let effective_proxy = crate::upstream::resolve_effective_proxy(
        provider.proxy_url.as_deref(),
        global_proxy.as_deref(),
    );
    let started = std::time::Instant::now();
    match tokio_time::timeout(
        timeout,
        state
            .upstream
            .request_with_proxy(upstream_req, effective_proxy),
    )
    .await
    {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            let body_bytes = match tokio_time::timeout(
                std::time::Duration::from_secs(5),
                Limited::new(resp.into_body(), ADMIN_UPSTREAM_MODELS_BODY_MAX_BYTES).collect(),
            )
            .await
            {
                Ok(Ok(collected)) => collected.to_bytes(),
                _ => Bytes::new(),
            };
            let latency_ms = started.elapsed().as_millis() as i64;
            let (ok, category, model_count, message) = if (200..300).contains(&status) {
                (
                    true,
                    "ok",
                    count_models_in_probe_body(&body_bytes, is_gemini),
                    None,
                )
            } else if matches!(status, 401 | 403) {
                (false, "auth", None, summarize_probe_error(&body_bytes))
            } else if matches!(status, 402 | 429) {
                (false, "quota", None, summarize_probe_error(&body_bytes))
            } else if matches!(status, 404 | 405) {
                (
                    false,
                    "endpoint_unsupported",
                    None,
                    summarize_probe_error(&body_bytes),
                )
            } else if status >= 500 {
                (
                    false,
                    "upstream_error",
                    None,
                    summarize_probe_error(&body_bytes),
                )
            } else {
                (
                    false,
                    "request_error",
                    None,
                    summarize_probe_error(&body_bytes),
                )
            };
            http::json(
                StatusCode::OK,
                &serde_json::json!({
                    "ok": ok,
                    "status": status,
                    "latency_ms": latency_ms,
                    "category": category,
                    "endpoint_id": endpoint.id,
                    "endpoint_name": endpoint.name,
                    "model_count": model_count,
                    "message": message,
                }),
            )
        }
        Ok(Err(error)) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": Value::Null,
                "latency_ms": started.elapsed().as_millis() as i64,
                "category": "network",
                "endpoint_id": endpoint.id,
                "endpoint_name": endpoint.name,
                "model_count": Value::Null,
                "message": error.to_string(),
            }),
        ),
        Err(_) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": Value::Null,
                "latency_ms": started.elapsed().as_millis() as i64,
                "category": "timeout",
                "endpoint_id": endpoint.id,
                "endpoint_name": endpoint.name,
                "model_count": Value::Null,
                "message": format!("timeout after {}ms", timeout.as_millis()),
            }),
        ),
    }
}

#[derive(Debug, Default, Deserialize)]
struct TestUpstreamModelReq {
    endpoint_id: Option<i64>,
    key_id: Option<i64>,
    model: Option<String>,
    prompt: Option<String>,
}

fn default_probe_model_for_provider(provider_type: &str) -> &'static str {
    match provider_type {
        "anthropic" => "claude-3-5-haiku-latest",
        "gemini" => "gemini-2.5-flash",
        "openai_codex_oauth" => "gpt-5.4",
        _ => "gpt-4o-mini",
    }
}

fn extract_model_probe_preview(provider_type: &str, body_bytes: &[u8]) -> Option<String> {
    let truncate = |s: &str| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut out: String = trimmed.chars().take(240).collect();
        if trimmed.chars().count() > 240 {
            out.push('…');
        }
        Some(out)
    };

    if let Ok(parsed) = serde_json::from_slice::<Value>(body_bytes) {
        if provider_type == "anthropic"
            && let Some(text) = parsed
                .get("content")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find_map(|item| item.get("text").and_then(Value::as_str))
                })
        {
            return truncate(text);
        }
        if provider_type == crate::gemini::PROVIDER_TYPE
            && let Some(text) = parsed
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|cand| cand.get("content"))
                .and_then(|content| content.get("parts"))
                .and_then(Value::as_array)
                .and_then(|parts| {
                    parts
                        .iter()
                        .find_map(|p| p.get("text").and_then(Value::as_str))
                })
        {
            return truncate(text);
        }
        if let Some(text) = parsed.get("output_text").and_then(Value::as_str) {
            return truncate(text);
        }
        if let Some(text) = parsed
            .get("output")
            .and_then(Value::as_array)
            .and_then(|items| {
                items.iter().find_map(|item| {
                    item.get("content")
                        .and_then(Value::as_array)
                        .and_then(|parts| {
                            parts
                                .iter()
                                .find_map(|p| p.get("text").and_then(Value::as_str))
                        })
                })
            })
        {
            return truncate(text);
        }
        if let Some(text) = parsed
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|choice| choice.get("message"))
            .and_then(|msg| msg.get("content"))
            .and_then(Value::as_str)
        {
            return truncate(text);
        }
    }

    // Fallback for SSE streaming responses (e.g. Codex OAuth / responses stream)
    let raw = String::from_utf8_lossy(body_bytes);
    let mut sse_text = String::new();
    for line in raw.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<Value>(data) {
            if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                sse_text.push_str(delta);
            } else if let Some(text) = event.get("text").and_then(Value::as_str) {
                sse_text.push_str(text);
            } else if let Some(delta) = event
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("delta"))
                .and_then(|d| d.get("content"))
                .and_then(Value::as_str)
            {
                sse_text.push_str(delta);
            }
        }
        if sse_text.chars().count() >= 240 {
            break;
        }
    }
    if !sse_text.trim().is_empty() {
        return truncate(&sse_text);
    }
    truncate(&raw)
}

async fn test_upstream_model(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path().to_string();
    let Some(provider_id) = parse_provider_id_with_suffix(&path, "/test") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid provider id");
    };

    let body = match http::read_body_limited(req, state.config.max_request_bytes).await {
        Ok((_, bytes)) if bytes.is_empty() => TestUpstreamModelReq::default(),
        Ok((_, bytes)) => match serde_json::from_slice::<TestUpstreamModelReq>(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => {
                return http::json_error(StatusCode::BAD_REQUEST, format!("invalid json: {error}"));
            }
        },
        Err(resp) => return *resp,
    };

    let snap = match state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
    {
        Ok(snap) => snap,
        Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let Some(provider) = snap.providers.iter().find(|p| p.id == provider_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "provider not found");
    };

    let endpoints = snap
        .endpoints_by_provider
        .get(&provider_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let endpoint = if let Some(endpoint_id) = body.endpoint_id {
        match endpoints.iter().find(|ep| ep.id == endpoint_id) {
            Some(ep) => ep,
            None => return http::json_error(StatusCode::BAD_REQUEST, "endpoint not found"),
        }
    } else {
        match endpoints
            .iter()
            .find(|ep| ep.enabled)
            .or_else(|| endpoints.first())
        {
            Some(ep) => ep,
            None => {
                return http::json_error(
                    StatusCode::BAD_REQUEST,
                    "provider has no configured endpoint",
                );
            }
        }
    };

    let keys = snap
        .keys_by_provider
        .get(&provider_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let key = if let Some(key_id) = body.key_id {
        match keys.iter().find(|k| k.id == key_id) {
            Some(k) => k,
            None => return http::json_error(StatusCode::BAD_REQUEST, "upstream key not found"),
        }
    } else {
        match keys.iter().find(|k| k.enabled).or_else(|| keys.first()) {
            Some(k) => k,
            None => {
                return http::json_error(StatusCode::BAD_REQUEST, "provider has no configured key");
            }
        }
    };

    let model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            snap.provider_models_by_provider
                .get(&provider_id)
                .and_then(|models| {
                    let mut names = models
                        .iter()
                        .filter(|(_, state)| state.enabled && state.available)
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>();
                    names.sort_unstable();
                    names.first().map(|s| (*s).to_string())
                })
        })
        .unwrap_or_else(|| default_probe_model_for_provider(&provider.provider_type).to_string());
    let prompt = body
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Reply with OK.");

    let is_codex_oauth = provider.provider_type == crate::codex_oauth::PROVIDER_TYPE;
    let is_anthropic = provider.provider_type == "anthropic";
    let is_gemini = provider.provider_type == crate::gemini::PROVIDER_TYPE;
    let is_responses = provider.provider_type == "openai_compatible_responses" || is_codex_oauth;

    let (api_format, uri, raw_payload) = if is_anthropic {
        let uri = match upstream_url::build_upstream_uri(&endpoint.base_url, "/messages") {
            Ok(uri) => uri,
            Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
        };
        let payload = serde_json::json!({
            "model": model,
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": prompt }],
        });
        (crate::types::ApiFormat::AnthropicMessages, uri, payload)
    } else if is_gemini {
        let path = format!("/models/{model}:generateContent");
        let uri = match upstream_url::build_upstream_uri_with_default_base(
            &endpoint.base_url,
            &path,
            crate::gemini::DEFAULT_BASE_PATH,
        ) {
            Ok(uri) => uri,
            Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
        };
        let payload = serde_json::json!({
            "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
            "generationConfig": { "maxOutputTokens": 16 },
        });
        (crate::types::ApiFormat::Gemini, uri, payload)
    } else if is_responses {
        let uri = match upstream_url::build_upstream_uri(&endpoint.base_url, "/responses") {
            Ok(uri) => uri,
            Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
        };
        let payload = if is_codex_oauth {
            serde_json::json!({
                "model": model,
                "instructions": "Reply briefly.",
                "input": [{
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": prompt }]
                }],
                "store": false,
                "stream": true,
            })
        } else {
            serde_json::json!({
                "model": model,
                "input": prompt,
                "max_output_tokens": 16,
                "stream": false,
            })
        };
        (crate::types::ApiFormat::Responses, uri, payload)
    } else {
        let uri = match upstream_url::build_upstream_uri(&endpoint.base_url, "/chat/completions") {
            Ok(uri) => uri,
            Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
        };
        let payload = serde_json::json!({
            "model": model,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": 16,
            "stream": false,
        });
        (crate::types::ApiFormat::ChatCompletions, uri, payload)
    };

    let body_bytes = match serde_json::to_vec(&raw_payload) {
        Ok(vec) => Bytes::from(vec),
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let override_ctx = RequestOverrideContext::new();
    let body_bytes =
        match provider
            .request_overrides
            .apply_body(body_bytes, api_format, &override_ctx)
        {
            Ok(bytes) => bytes,
            Err(error) => {
                return http::json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("failed to apply provider request body overrides: {error}"),
                );
            }
        };

    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header("content-type", "application/json");
    if is_anthropic {
        builder = builder.header("anthropic-version", crate::anthropic::VERSION);
    } else if !is_gemini && !is_codex_oauth {
        builder = builder.header("Authorization", format!("Bearer {}", key.secret));
    }
    let mut upstream_req = match builder.body(Full::new(body_bytes)) {
        Ok(req) => req,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    if is_anthropic {
        crate::anthropic::apply_upstream_auth(upstream_req.headers_mut(), &key.secret);
    } else if is_gemini {
        crate::gemini::apply_upstream_auth(upstream_req.headers_mut(), &key.secret);
    } else if is_codex_oauth {
        let prepared = match state.codex_oauth.prepare_auth(&state, key.id, false).await {
            Ok(auth) => auth,
            Err(err) => {
                return http::json(
                    StatusCode::OK,
                    &serde_json::json!({
                        "ok": false,
                        "status": Value::Null,
                        "model": model,
                        "endpoint_id": endpoint.id,
                        "endpoint_name": endpoint.name,
                        "key_id": key.id,
                        "key_name": key.name,
                        "ttft_ms": Value::Null,
                        "total_ms": 0,
                        "preview": Value::Null,
                        "error": err.message,
                    }),
                );
            }
        };
        let codex_version = state.runtime_settings.codex_client_version();
        crate::codex_oauth::apply_codex_headers(
            upstream_req.headers_mut(),
            &prepared,
            &codex_version,
        );
    }
    if let Err(error) = provider.request_overrides.apply_headers(
        upstream_req.headers_mut(),
        api_format,
        &override_ctx,
    ) {
        return http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to apply provider request header overrides: {error}"),
        );
    }

    let timeout = provider
        .request_timeout_ms
        .map(|ms| std::time::Duration::from_millis(ms.clamp(1_000, 30_000)))
        .unwrap_or_else(|| {
            state
                .config
                .upstream_request_timeout
                .min(std::time::Duration::from_secs(30))
        });
    let global_proxy = state.runtime_settings.outbound_proxy_url();
    let effective_proxy = crate::upstream::resolve_effective_proxy(
        provider.proxy_url.as_deref(),
        global_proxy.as_deref(),
    );
    let started = std::time::Instant::now();
    match tokio_time::timeout(
        timeout,
        state
            .upstream
            .request_with_proxy(upstream_req, effective_proxy),
    )
    .await
    {
        Ok(Ok(resp)) => {
            let ttft_ms = started.elapsed().as_millis() as i64;
            let status = resp.status().as_u16();
            let remaining = timeout
                .saturating_sub(started.elapsed())
                .max(std::time::Duration::from_secs(2));
            let body_bytes = match tokio_time::timeout(
                remaining,
                Limited::new(resp.into_body(), ADMIN_UPSTREAM_TEST_BODY_MAX_BYTES * 8).collect(),
            )
            .await
            {
                Ok(Ok(collected)) => collected.to_bytes(),
                _ => Bytes::new(),
            };
            let total_ms = started.elapsed().as_millis() as i64;
            let ok = (200..300).contains(&status);
            let (preview, error) = if ok {
                (
                    extract_model_probe_preview(&provider.provider_type, &body_bytes),
                    None,
                )
            } else {
                (None, summarize_probe_error(&body_bytes))
            };
            http::json(
                StatusCode::OK,
                &serde_json::json!({
                    "ok": ok,
                    "status": status,
                    "model": model,
                    "endpoint_id": endpoint.id,
                    "endpoint_name": endpoint.name,
                    "key_id": key.id,
                    "key_name": key.name,
                    "ttft_ms": ttft_ms,
                    "total_ms": total_ms,
                    "preview": preview,
                    "error": error,
                }),
            )
        }
        Ok(Err(error)) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": Value::Null,
                "model": model,
                "endpoint_id": endpoint.id,
                "endpoint_name": endpoint.name,
                "key_id": key.id,
                "key_name": key.name,
                "ttft_ms": Value::Null,
                "total_ms": started.elapsed().as_millis() as i64,
                "preview": Value::Null,
                "error": error,
            }),
        ),
        Err(_) => http::json(
            StatusCode::OK,
            &serde_json::json!({
                "ok": false,
                "status": Value::Null,
                "model": model,
                "endpoint_id": endpoint.id,
                "endpoint_name": endpoint.name,
                "key_id": key.id,
                "key_name": key.name,
                "ttft_ms": Value::Null,
                "total_ms": started.elapsed().as_millis() as i64,
                "preview": Value::Null,
                "error": format!("timeout after {}ms", timeout.as_millis()),
            }),
        ),
    }
}

async fn update_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(key_id) = parse_id_suffix(path, "/api/v1/keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };

    let (_, patch, _raw) =
        match http::read_json_limited::<PatchKeyReq>(req, state.config.max_request_bytes).await {
            Ok(v) => v,
            Err(resp) => return *resp,
        };

    let keys = match state.db.list_upstream_keys(&state.config.master_key).await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Some(mut current) = keys.into_iter().find(|k| k.id == key_id) else {
        return http::json_error(StatusCode::NOT_FOUND, "key not found");
    };

    let providers = match state.db.list_upstream_providers().await {
        Ok(providers) => providers,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let codex_provider = providers.iter().any(|provider| {
        provider.id == current.provider_id
            && provider.provider_type == crate::codex_oauth::PROVIDER_TYPE
    });
    if codex_provider && patch.secret.is_some() {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "Codex OAuth credentials can only be updated by signing in again",
        );
    }

    if let Some(name) = patch.name {
        if name.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "name is empty");
        }
        current.name = name.trim().to_string();
    }
    if let Some(secret) = patch.secret {
        if secret.trim().is_empty() {
            return http::json_error(StatusCode::BAD_REQUEST, "secret is empty");
        }
        current.secret = secret.trim().to_string();
    }
    if let Some(v) = patch.enabled {
        current.enabled = v;
    }
    if let Some(v) = patch.priority {
        current.priority = v;
    }
    if let Some(v) = patch.weight {
        current.weight = v;
    }

    if let Err(e) = state
        .db
        .update_upstream_key(&state.config.master_key, &current, util::now_ms())
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    state.caches.upstream.invalidate();
    if patch.enabled == Some(false) {
        state.affinity.purge_upstream_key(key_id);
    }
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn delete_key(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let Some(key_id) = parse_id_suffix(path, "/api/v1/keys/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid key id");
    };

    match state.db.delete_upstream_key(key_id).await {
        Ok(()) => {
            state.caches.upstream.invalidate();
            state.quota.purge_key(key_id);
            state.affinity.purge_upstream_key(key_id);
            http::empty(StatusCode::NO_CONTENT)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn list_routes(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    match state.db.list_model_routes().await {
        Ok(routes) => http::json(StatusCode::OK, &routes),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct UpsertRouteReq {
    enabled: bool,
    #[serde(alias = "providerIds")]
    provider_ids: Vec<i64>,
}

async fn upsert_route(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let model_name = req
        .uri()
        .path()
        .strip_prefix("/api/v1/routes/")
        .unwrap_or("")
        .trim_matches('/')
        .to_string();
    if model_name.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "missing model name");
    }
    let (_, body, _raw) = match http::read_json_limited::<UpsertRouteReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    if let Err(e) = state
        .db
        .upsert_model_route(
            &model_name,
            body.enabled,
            &body.provider_ids,
            util::now_ms(),
        )
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if let Err(e) = state
        .db
        .adapt_legacy_route(&model_name, body.enabled, &body.provider_ids)
        .await
    {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    state.caches.upstream.invalidate();
    http::json(StatusCode::OK, &serde_json::json!({ "ok": true }))
}

async fn list_prices(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    struct LazyPriceJson<'a>(&'a crate::pricing::PriceCard);

    impl Serialize for LazyPriceJson<'_> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            self.0.to_json().serialize(serializer)
        }
    }

    #[derive(Serialize)]
    struct PriceListItem<'a> {
        id: i64,
        provider_id: Option<i64>,
        model_name: &'a str,
        display: Option<&'a crate::db::price_sync::CloudDisplayMeta>,
        source: Option<&'a str>,
        source_version: Option<&'a str>,
        price_data: LazyPriceJson<'a>,
        created_at_ms: i64,
        updated_at_ms: i64,
    }

    let (display, sources) =
        match tokio::try_join!(state.db.cloud_display(), state.db.price_sources()) {
            Ok(v) => v,
            Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    let provider_id = query_i64(req.uri().query(), "provider_id");

    match state.db.list_latest_model_prices().await {
        Ok(items) => {
            let out: Vec<PriceListItem<'_>> = items
                .iter()
                .filter(|p| provider_id.is_none_or(|id| p.provider_id == Some(id)))
                .map(|p| {
                    let meta = sources.get(&p.id);
                    PriceListItem {
                        id: p.id,
                        provider_id: p.provider_id,
                        model_name: &p.model_name,
                        display: display.get(&p.model_name),
                        source: meta.map(|v| v.source.as_ref()),
                        source_version: meta.and_then(|v| v.source_version.as_deref()),
                        price_data: LazyPriceJson(&p.price),
                        created_at_ms: p.created_at_ms,
                        updated_at_ms: p.updated_at_ms,
                    }
                })
                .collect();
            let resp = http::json(StatusCode::OK, &out);
            drop(out);
            drop(items);
            drop(display);
            drop(sources);
            util::trim_allocator_memory();
            resp
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct CreatePriceReq {
    #[serde(alias = "providerId")]
    provider_id: Option<i64>,
    #[serde(alias = "modelName")]
    model_name: String,
    #[serde(alias = "priceData")]
    price_data: Value,
}

#[derive(Debug, Deserialize)]
struct UpdatePriceReq {
    #[serde(alias = "priceData")]
    price_data: Value,
}

fn validate_complete_price_data(price_data: &Value) -> Result<String, String> {
    if !price_data.is_object() {
        return Err("price_data must be an object".to_string());
    }
    let card = PriceCard::from_json(price_data)?;
    card.validate_complete()?;
    serde_json::to_string(price_data).map_err(|error| format!("invalid price_data: {error}"))
}

async fn reconcile_after_price_change(state: &SharedState, price_id: i64) -> (u64, bool) {
    match reconcile_unpriced_usage(state, i64::MIN, i64::MAX).await {
        Ok(backfilled_requests) => (backfilled_requests, false),
        Err(error) => {
            log::warn!(
                "price version {} changed but historical usage reconciliation failed: {}",
                price_id,
                error
            );
            (0, true)
        }
    }
}

pub(crate) async fn reconcile_unpriced_usage(
    state: &SharedState,
    time_from_ms: i64,
    time_to_ms: i64,
) -> Result<u64, crate::db::DbError> {
    let incomplete_ids = state
        .caches
        .query
        .get_or_load_incomplete_price_version_ids(&state.db)
        .await?;
    let keys = state
        .db
        .list_pricing_reconciliation_keys_with_incomplete(time_from_ms, time_to_ms, &incomplete_ids)
        .await?;
    if keys.is_empty() {
        return Ok(0);
    }

    let mut existing_version_ids = keys
        .iter()
        .filter_map(|key| key.price_version_id)
        .collect::<Vec<_>>();
    existing_version_ids.sort_unstable();
    existing_version_ids.dedup();
    let existing_versions = state
        .caches
        .query
        .get_or_load_price_versions(&state.db, &existing_version_ids)
        .await?;
    let existing_versions = existing_versions
        .into_iter()
        .map(|version| (version.id, version))
        .collect::<HashMap<_, _>>();
    let snapshot = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .map_err(crate::db::DbError::new)?;

    let mut backfilled_requests = 0_u64;
    for key in keys {
        let usage = Usage {
            input_tokens: i64::from(key.has_input_tokens),
            output_tokens: i64::from(key.has_output_tokens),
            cache_read_input_tokens: i64::from(key.has_cache_read_input_tokens),
            cache_creation_input_tokens: i64::from(key.has_cache_creation_input_tokens),
            reasoning_output_tokens: 0,
        };
        let already_priceable = key
            .price_version_id
            .and_then(|version_id| existing_versions.get(&version_id))
            .zip(key.price_tier_index)
            .is_some_and(|(version, tier_index)| {
                version.card.cost_for_usage(&usage, tier_index).is_some()
            });
        if already_priceable {
            continue;
        }

        let price = match key.provider_id {
            Some(provider_id) => {
                snapshot.find_price_for_historical_request(provider_id, &key.model)
            }
            None => snapshot.find_global_price(&key.model),
        };
        let Some(price) = price else {
            continue;
        };
        if price.card.cost_for_usage(&usage, 0).is_none() {
            continue;
        }
        backfilled_requests = backfilled_requests.saturating_add(
            state
                .db
                .rebind_pricing_usage_group(&key, &price, time_from_ms, time_to_ms)
                .await?,
        );
    }
    util::trim_allocator_memory();
    Ok(backfilled_requests)
}

async fn create_price(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _raw) = match http::read_json_limited::<CreatePriceReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };
    if body.model_name.trim().is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "model_name is empty");
    }
    let json_str = match validate_complete_price_data(&body.price_data) {
        Ok(value) => value,
        Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
    };
    if let Some(provider_id) = body.provider_id {
        let providers = match state.db.list_upstream_providers().await {
            Ok(v) => v,
            Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        if !providers
            .into_iter()
            .any(|provider| provider.id == provider_id)
        {
            return http::json_error(StatusCode::NOT_FOUND, "provider not found");
        }
    }
    let id = match state
        .db
        .insert_model_price(
            body.provider_id,
            body.model_name.trim(),
            &json_str,
            util::now_ms(),
        )
        .await
    {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    state.caches.upstream.invalidate();
    let (backfilled_requests, history_recalculation_pending) =
        reconcile_after_price_change(&state, id).await;
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "id": id,
            "backfilled_requests": backfilled_requests,
            "history_recalculation_pending": history_recalculation_pending
        }),
    )
}

async fn update_price(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(price_id) = parse_id_suffix(req.uri().path(), "/api/v1/prices/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid price id");
    };
    let (_, body, _raw) = match http::read_json_limited::<UpdatePriceReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let json_str = match validate_complete_price_data(&body.price_data) {
        Ok(value) => value,
        Err(error) => return http::json_error(StatusCode::BAD_REQUEST, error),
    };
    let id = match state
        .db
        .update_model_price(price_id, &json_str, util::now_ms())
        .await
    {
        Ok(Some(id)) => id,
        Ok(None) => return http::json_error(StatusCode::NOT_FOUND, "active price not found"),
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    state.caches.upstream.invalidate();
    let (backfilled_requests, history_recalculation_pending) =
        reconcile_after_price_change(&state, id).await;
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "id": id,
            "replaced_price_id": price_id,
            "backfilled_requests": backfilled_requests,
            "history_recalculation_pending": history_recalculation_pending
        }),
    )
}

async fn delete_price(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let Some(price_id) = parse_id_suffix(req.uri().path(), "/api/v1/prices/") else {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid price id");
    };
    let deactivated = match state
        .db
        .deactivate_model_price(price_id, util::now_ms())
        .await
    {
        Ok(Some(price)) => price,
        Ok(None) => return http::json_error(StatusCode::NOT_FOUND, "active price not found"),
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    state.caches.upstream.invalidate();
    let (backfilled_requests, history_recalculation_pending) =
        reconcile_after_price_change(&state, price_id).await;
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "ok": true,
            "deactivated_price_id": price_id,
            "provider_id": deactivated.provider_id,
            "model_name": deactivated.model_name,
            "backfilled_requests": backfilled_requests,
            "history_recalculation_pending": history_recalculation_pending
        }),
    )
}

async fn get_price(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let path = req.uri().path();
    let model_name = path
        .strip_prefix("/api/v1/prices/")
        .unwrap_or("")
        .trim_matches('/');
    if model_name.is_empty() {
        return http::json_error(StatusCode::BAD_REQUEST, "missing model name");
    }

    let provider_id = query_i64(req.uri().query(), "provider_id");
    let items = match state.db.list_latest_model_prices().await {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let price = if let Some(provider_id) = provider_id {
        items
            .iter()
            .find(|p| p.model_name == model_name && p.provider_id == Some(provider_id))
            .or_else(|| {
                items
                    .iter()
                    .find(|p| p.model_name == model_name && p.provider_id.is_none())
            })
    } else {
        items
            .iter()
            .find(|p| p.model_name == model_name && p.provider_id.is_none())
            .or_else(|| items.iter().find(|p| p.model_name == model_name))
    };
    let Some(p) = price else {
        return http::json_error(StatusCode::NOT_FOUND, "price not found");
    };
    let target_names = std::collections::BTreeSet::from([p.model_name.clone()]);
    let (display, source_meta) = match tokio::try_join!(
        state.db.cloud_display_for_models(&target_names),
        state.db.price_source_for_id(p.id),
    ) {
        Ok(v) => v,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "id": p.id,
            "provider_id": p.provider_id,
            "model_name": p.model_name,
            "display": display.get(&p.model_name),
            "source": source_meta.as_ref().map(|v| v.source.as_ref()),
            "source_version": source_meta.as_ref().and_then(|v| v.source_version.as_deref()),
            "price_data": p.price.to_json(),
            "created_at_ms": p.created_at_ms,
            "updated_at_ms": p.updated_at_ms
        }),
    )
}

async fn system_config(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let config = &state.config;
    let payload = serde_json::json!({
        "build": build_info(),
        "capabilities": {"websocket":true,"websocket_to_http":true,"http_to_websocket":false,"response_rewrite":false,"request_rewrite":true},
        "connection": {
            "api_base": format!("http://{}", config.listen_addr),
            "healthz_path": "/healthz",
            "readyz_path": "/readyz",
            "metrics_path": "/metrics",
        },
        "basic": {
            "db_dsn": config.db_dsn,
            "static_dir": config.static_dir,
            "max_request_bytes": config.max_request_bytes,
            "usage_capture_bytes": config.usage_capture_bytes,
            "usage_capture_tail_bytes": config.usage_capture_tail_bytes,
            "log_queue_capacity": config.log_queue_capacity,
            "stats_flush_interval_ms": config.stats_flush_interval.as_millis() as u64,
        },
        "routing": {
            "endpoint_selector_strategy": format!("{:?}", config.endpoint_selector_strategy).to_ascii_lowercase(),
            "inject_include_usage": config.inject_include_usage,
            "upstream_cache_ttl_ms": config.upstream_cache_ttl.as_millis() as u64,
            "upstream_cache_stale_grace_ms": config.upstream_cache_stale_grace.as_millis() as u64,
            "api_key_cache_ttl_ms": config.api_key_cache_ttl.as_millis() as u64,
            "api_key_cache_max_entries": config.api_key_cache_max_entries,
        },
        "stability": {
            "circuit_breaker_failure_threshold": config.circuit_breaker_failure_threshold,
            "circuit_breaker_open_ms": config.circuit_breaker_open_ms,
            "upstream_connect_timeout_ms": config.upstream_connect_timeout.as_millis() as u64,
            "upstream_request_timeout_ms": config.upstream_request_timeout.as_millis() as u64,
        },
        "retention": {
            "request_log_retention_days": config.request_log_retention_days,
            "stats_daily_retention_days": config.stats_daily_retention_days,
            "cleanup_interval_ms": config.retention_cleanup_interval.as_millis() as u64,
            "delete_batch": config.retention_delete_batch,
            "archive_enabled": config.request_log_archive_enabled,
            "archive_dir": config.request_log_archive_dir,
            "archive_compress": config.request_log_archive_compress,
        }
    });
    http::json(StatusCode::OK, &payload)
}

async fn stats_daily(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let api_key_id = query_i64(req.uri().query(), "api_key_id").unwrap_or(0);
    let days = query_i64(req.uri().query(), "days")
        .unwrap_or(378)
        .clamp(1, 2000);

    let now = time::OffsetDateTime::now_utc();
    let end = now;
    let start = now - time::Duration::days(days - 1);
    let fmt = time::format_description::parse("[year][month][day]").expect("valid date format");
    let start_str = start
        .format(&fmt)
        .unwrap_or_else(|_| "19700101".to_string());
    let end_str = end.format(&fmt).unwrap_or_else(|_| "19700101".to_string());

    match state
        .db
        .list_stats_daily_range(api_key_id, &start_str, &end_str)
        .await
    {
        Ok(rows) => http::json(StatusCode::OK, &rows),
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn stats_series_points(
    from_ms: i64,
    to_ms: i64,
    interval_ms: i64,
    buckets: Vec<(i64, crate::types::StatsOverviewAggRow)>,
) -> (crate::types::StatsOverviewAggRow, Vec<Value>) {
    let mut aggregate = crate::types::StatsOverviewAggRow::default();
    let mut buckets = buckets.into_iter().peekable();
    let first = (from_ms + ASIA_SHANGHAI_OFFSET_MS).div_euclid(interval_ms) * interval_ms
        - ASIA_SHANGHAI_OFFSET_MS;
    let mut points = Vec::new();
    for start in (first..=to_ms).step_by(interval_ms as usize) {
        let row = if buckets.peek().is_some_and(|(time, _)| *time == start) {
            buckets.next().map(|(_, row)| row).unwrap_or_default()
        } else {
            crate::types::StatsOverviewAggRow::default()
        };
        aggregate.accumulate(&row);
        points.push(serde_json::json!({
            "bucket_start_ms": start,
            "request_success": row.request_success,
            "request_failed": row.request_failed,
            "input_tokens": row.input_tokens,
            "output_tokens": row.output_tokens,
            "cache_read_input_tokens": row.cache_read_input_tokens,
            "cache_creation_input_tokens": row.cache_creation_input_tokens,
            "usage_observed_requests": row.usage_observed_requests,
        }));
    }
    (aggregate, points)
}

async fn stats_overview(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let query = req.uri().query();
    let period = query_string(query, "period").unwrap_or_else(|| "today".to_string());
    let now_ms = util::now_ms();
    let (from_ms, to_ms) = match resolve_stats_overview_window(query, period.as_str(), now_ms) {
        Ok(window) => window,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };

    if let Err(error) = reconcile_unpriced_usage(&state, from_ms, to_ms).await {
        return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
    }

    let interval_ms = if matches!(
        period.as_str(),
        "week" | "month" | "7d" | "30d" | "this_month"
    ) || to_ms.saturating_sub(from_ms) > 48 * MILLIS_PER_HOUR
    {
        MILLIS_PER_DAY
    } else {
        MILLIS_PER_HOUR
    };
    let quantize_window = period != "custom" || query_i64(query, "from_ms").is_none();
    let (cube_res, snapshot_res) = tokio::join!(
        state.caches.query.get_or_load_overview_cube(
            &state.db,
            from_ms,
            to_ms,
            interval_ms,
            quantize_window,
        ),
        state
            .caches
            .upstream
            .get(&state.db, &state.config.master_key),
    );
    let cube = match cube_res {
        Ok(rows) => rows,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let snapshot = match snapshot_res {
        Ok(snapshot) => snapshot,
        Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let crate::cache::query_cache::FoldedStatsOverview {
        buckets,
        series_cost_groups,
        pricing_groups,
        usage_breakdown_all,
        api_key_breakdown_rows,
    } = crate::cache::query_cache::fold_stats_overview_cube(&cube);
    let (agg, mut points) = stats_series_points(from_ms, to_ms, interval_ms, buckets);
    // Preserve legacy by_model / by_provider contract (usage-observed rows only)
    let usage_breakdown = usage_breakdown_all
        .iter()
        .filter(|row| row.usage_observed)
        .cloned()
        .collect::<Vec<_>>();
    let by_model = usage_breakdown
        .iter()
        .map(|row| StatsUsageBreakdownRow {
            model: row.model.clone(),
            provider_id: None,
            provider_name: None,
            ..row.clone()
        })
        .collect::<Vec<_>>();
    let by_provider = usage_breakdown
        .iter()
        .map(|row| StatsUsageBreakdownRow {
            model: None,
            provider_id: row.provider_id,
            provider_name: row.provider_name.clone(),
            ..row.clone()
        })
        .collect::<Vec<_>>();
    let mut price_version_ids = pricing_groups
        .iter()
        .filter_map(|group| group.price_version_id)
        .chain(series_cost_groups.iter().filter_map(|g| g.price_version_id))
        .chain(
            usage_breakdown_all
                .iter()
                .filter_map(|group| group.price_version_id),
        )
        .chain(
            api_key_breakdown_rows
                .iter()
                .filter_map(|row| row.price_version_id),
        )
        .collect::<Vec<_>>();
    price_version_ids.sort_unstable();
    price_version_ids.dedup();
    let price_versions = match state
        .caches
        .query
        .get_or_load_price_versions(&state.db, &price_version_ids)
        .await
    {
        Ok(versions) => versions,
        Err(error) => {
            return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
        }
    };
    let price_cards_by_id = price_versions
        .iter()
        .map(|version| (version.id, &version.card))
        .collect::<HashMap<_, _>>();
    let provider_multipliers = snapshot.cost_multipliers();

    let eval_row_cost = |provider_id: Option<i64>,
                         price_version_id: Option<i64>,
                         tier_index: Option<i32>,
                         input_tokens: i64,
                         output_tokens: i64,
                         cache_read_input_tokens: i64,
                         cache_creation_input_tokens: i64|
     -> Option<rust_decimal::Decimal> {
        let vid = price_version_id?;
        let card = price_cards_by_id.get(&vid)?;
        let usage = Usage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
            reasoning_output_tokens: 0,
        };
        let mult = provider_id.and_then(|pid| provider_multipliers.get(&pid).copied());
        let cost = card
            .cost_for_usage(&usage, tier_index.unwrap_or(0))?
            .scaled(mult);
        Some(cost.input_usd + cost.output_usd)
    };

    // Per-bucket cost aggregation & authoritative overview totals (respecting cost_multiplier)
    let mut bucket_cost_map: HashMap<i64, (rust_decimal::Decimal, i64, i64)> = HashMap::new();
    let mut total_estimated_cost = rust_decimal::Decimal::ZERO;
    let mut total_priced_requests = 0_i64;
    let mut total_unpriced_requests = 0_i64;
    for group in &series_cost_groups {
        let entry = bucket_cost_map.entry(group.bucket_start_ms).or_insert((
            rust_decimal::Decimal::ZERO,
            0,
            0,
        ));
        if let Some(cost) = eval_row_cost(
            group.provider_id,
            group.price_version_id,
            group.price_tier_index,
            group.input_tokens,
            group.output_tokens,
            group.cache_read_input_tokens,
            group.cache_creation_input_tokens,
        ) {
            entry.0 += cost;
            entry.1 += group.request_count;
            total_estimated_cost += cost;
            total_priced_requests += group.request_count;
        } else {
            entry.2 += group.request_count;
            total_unpriced_requests += group.request_count;
        }
    }
    for point in &mut points {
        if let Some(obj) = point.as_object_mut()
            && let Some(bucket_start_ms) = obj.get("bucket_start_ms").and_then(Value::as_i64)
        {
            let (cost, priced, unpriced) = bucket_cost_map
                .get(&bucket_start_ms)
                .copied()
                .unwrap_or((rust_decimal::Decimal::ZERO, 0, 0));
            obj.insert(
                "cost_usd".to_string(),
                Value::String(cost.normalize().to_string()),
            );
            obj.insert("priced_requests".to_string(), Value::from(priced));
            obj.insert("unpriced_requests".to_string(), Value::from(unpriced));
        }
    }

    #[derive(Default)]
    struct DimAcc {
        requests: i64,
        failed: i64,
        duration_ms_sum: i64,
        input_tokens: i64,
        output_tokens: i64,
        cache_read_input_tokens: i64,
        cache_creation_input_tokens: i64,
        usage_observed_requests: i64,
        cost_usd: rust_decimal::Decimal,
        priced_requests: i64,
        unpriced_requests: i64,
    }
    impl DimAcc {
        #[allow(clippy::too_many_arguments)]
        fn push(
            &mut self,
            requests: i64,
            failed: i64,
            duration_ms_sum: i64,
            usage_observed: bool,
            input_tokens: i64,
            output_tokens: i64,
            cache_read_input_tokens: i64,
            cache_creation_input_tokens: i64,
            cost: Option<rust_decimal::Decimal>,
        ) {
            self.requests += requests;
            self.failed += failed;
            self.duration_ms_sum += duration_ms_sum;
            if usage_observed {
                self.usage_observed_requests += requests;
                self.input_tokens += input_tokens;
                self.output_tokens += output_tokens;
                self.cache_read_input_tokens += cache_read_input_tokens;
                self.cache_creation_input_tokens += cache_creation_input_tokens;
                if let Some(c) = cost {
                    self.cost_usd += c;
                    self.priced_requests += requests;
                } else {
                    self.unpriced_requests += requests;
                }
            }
        }
        fn total_tokens(&self) -> i64 {
            self.input_tokens
                + self.output_tokens
                + self.cache_read_input_tokens
                + self.cache_creation_input_tokens
        }
        fn success_rate(&self) -> f64 {
            if self.requests > 0 {
                ((self.requests - self.failed) as f64 / self.requests as f64) * 100.0
            } else {
                0.0
            }
        }
        fn avg_latency_ms(&self) -> i64 {
            if self.requests > 0 {
                self.duration_ms_sum / self.requests
            } else {
                0
            }
        }
        fn cache_hit_rate(&self) -> Option<f64> {
            let prompt =
                self.input_tokens + self.cache_read_input_tokens + self.cache_creation_input_tokens;
            if self.usage_observed_requests > 0 && prompt > 0 {
                Some((self.cache_read_input_tokens as f64 / prompt as f64) * 100.0)
            } else {
                None
            }
        }
    }

    let mut model_acc: HashMap<Option<String>, DimAcc> = HashMap::new();
    let mut provider_acc: HashMap<Option<i64>, (Option<String>, DimAcc)> = HashMap::new();
    for row in &usage_breakdown_all {
        let cost = if row.usage_observed {
            eval_row_cost(
                row.provider_id,
                row.price_version_id,
                row.price_tier_index,
                row.input_tokens,
                row.output_tokens,
                row.cache_read_input_tokens,
                row.cache_creation_input_tokens,
            )
        } else {
            None
        };
        model_acc.entry(row.model.clone()).or_default().push(
            row.request_count,
            row.failed_requests,
            row.duration_ms_sum,
            row.usage_observed,
            row.input_tokens,
            row.output_tokens,
            row.cache_read_input_tokens,
            row.cache_creation_input_tokens,
            cost,
        );
        let entry = provider_acc
            .entry(row.provider_id)
            .or_insert_with(|| (row.provider_name.clone(), DimAcc::default()));
        if entry.0.is_none() && row.provider_name.is_some() {
            entry.0 = row.provider_name.clone();
        }
        entry.1.push(
            row.request_count,
            row.failed_requests,
            row.duration_ms_sum,
            row.usage_observed,
            row.input_tokens,
            row.output_tokens,
            row.cache_read_input_tokens,
            row.cache_creation_input_tokens,
            cost,
        );
    }

    let mut api_key_acc: HashMap<i64, (Option<String>, DimAcc)> = HashMap::new();
    for row in &api_key_breakdown_rows {
        let cost = if row.usage_observed {
            eval_row_cost(
                row.provider_id,
                row.price_version_id,
                row.price_tier_index,
                row.input_tokens,
                row.output_tokens,
                row.cache_read_input_tokens,
                row.cache_creation_input_tokens,
            )
        } else {
            None
        };
        let entry = api_key_acc
            .entry(row.api_key_id)
            .or_insert_with(|| (row.api_key_name.clone(), DimAcc::default()));
        if entry.0.is_none() && row.api_key_name.is_some() {
            entry.0 = row.api_key_name.clone();
        }
        entry.1.push(
            row.request_count,
            row.failed_requests,
            row.duration_ms_sum,
            row.usage_observed,
            row.input_tokens,
            row.output_tokens,
            row.cache_read_input_tokens,
            row.cache_creation_input_tokens,
            cost,
        );
    }

    let mut model_metrics_rows = model_acc.into_iter().collect::<Vec<_>>();
    model_metrics_rows.sort_by(|a, b| {
        b.1.cost_usd
            .cmp(&a.1.cost_usd)
            .then_with(|| b.1.total_tokens().cmp(&a.1.total_tokens()))
            .then_with(|| b.1.requests.cmp(&a.1.requests))
    });
    let model_metrics_json = model_metrics_rows
        .into_iter()
        .map(|(model, acc)| {
            serde_json::json!({
                "model": model,
                "requests": acc.requests,
                "failed": acc.failed,
                "success_rate": acc.success_rate(),
                "avg_latency_ms": acc.avg_latency_ms(),
                "cache_hit_rate": acc.cache_hit_rate(),
                "input_tokens": acc.input_tokens,
                "output_tokens": acc.output_tokens,
                "cache_read_input_tokens": acc.cache_read_input_tokens,
                "cache_creation_input_tokens": acc.cache_creation_input_tokens,
                "total_tokens": acc.total_tokens(),
                "usage_observed_requests": acc.usage_observed_requests,
                "cost_usd": acc.cost_usd.normalize().to_string(),
                "priced_requests": acc.priced_requests,
                "unpriced_requests": acc.unpriced_requests,
            })
        })
        .collect::<Vec<_>>();

    let mut provider_metrics_rows = provider_acc.into_iter().collect::<Vec<_>>();
    provider_metrics_rows.sort_by(|a, b| {
        b.1.1
            .cost_usd
            .cmp(&a.1.1.cost_usd)
            .then_with(|| b.1.1.total_tokens().cmp(&a.1.1.total_tokens()))
            .then_with(|| b.1.1.requests.cmp(&a.1.1.requests))
    });
    let provider_metrics_json = provider_metrics_rows
        .into_iter()
        .map(|(provider_id, (provider_name, acc))| {
            serde_json::json!({
                "provider_id": provider_id,
                "provider_name": provider_name,
                "requests": acc.requests,
                "failed": acc.failed,
                "success_rate": acc.success_rate(),
                "avg_latency_ms": acc.avg_latency_ms(),
                "cache_hit_rate": acc.cache_hit_rate(),
                "input_tokens": acc.input_tokens,
                "output_tokens": acc.output_tokens,
                "cache_read_input_tokens": acc.cache_read_input_tokens,
                "cache_creation_input_tokens": acc.cache_creation_input_tokens,
                "total_tokens": acc.total_tokens(),
                "usage_observed_requests": acc.usage_observed_requests,
                "cost_usd": acc.cost_usd.normalize().to_string(),
                "priced_requests": acc.priced_requests,
                "unpriced_requests": acc.unpriced_requests,
            })
        })
        .collect::<Vec<_>>();

    let mut api_key_rows = api_key_acc.into_iter().collect::<Vec<_>>();
    api_key_rows.sort_by(|a, b| {
        b.1.1
            .cost_usd
            .cmp(&a.1.1.cost_usd)
            .then_with(|| b.1.1.total_tokens().cmp(&a.1.1.total_tokens()))
            .then_with(|| b.1.1.requests.cmp(&a.1.1.requests))
    });
    let by_api_key_json = api_key_rows
        .into_iter()
        .map(|(api_key_id, (api_key_name, acc))| {
            serde_json::json!({
                "api_key_id": api_key_id,
                "api_key_name": api_key_name,
                "requests": acc.requests,
                "failed": acc.failed,
                "success_rate": acc.success_rate(),
                "avg_latency_ms": acc.avg_latency_ms(),
                "cache_hit_rate": acc.cache_hit_rate(),
                "input_tokens": acc.input_tokens,
                "output_tokens": acc.output_tokens,
                "cache_read_input_tokens": acc.cache_read_input_tokens,
                "cache_creation_input_tokens": acc.cache_creation_input_tokens,
                "total_tokens": acc.total_tokens(),
                "usage_observed_requests": acc.usage_observed_requests,
                "cost_usd": acc.cost_usd.normalize().to_string(),
                "priced_requests": acc.priced_requests,
                "unpriced_requests": acc.unpriced_requests,
            })
        })
        .collect::<Vec<_>>();

    let pricing_versions_json = price_versions
        .into_iter()
        .map(|version| {
            serde_json::json!({
                "id": version.id,
                "card": version.card.to_json(),
            })
        })
        .collect::<Vec<_>>();
    let pricing_groups_json = pricing_groups
        .into_iter()
        .map(|group| {
            serde_json::json!({
                "price_version_id": group.price_version_id,
                "tier_index": group.price_tier_index,
                "request_count": group.request_count,
                "input_tokens": group.input_tokens,
                "output_tokens": group.output_tokens,
                "cache_read_input_tokens": group.cache_read_input_tokens,
                "cache_creation_input_tokens": group.cache_creation_input_tokens,
            })
        })
        .collect::<Vec<_>>();

    let requests_total = agg.request_success + agg.request_failed;
    let failed_total = agg.request_failed;
    let total_tokens = agg.input_tokens
        + agg.output_tokens
        + agg.cache_read_input_tokens
        + agg.cache_creation_input_tokens;
    let visible_output_tokens = agg
        .output_tokens
        .saturating_sub(agg.reasoning_output_tokens);
    let p95 = approximate_p95_latency_ms(&[
        agg.latency_lt_500ms,
        agg.latency_lt_1000ms,
        agg.latency_lt_2000ms,
        agg.latency_lt_5000ms,
        agg.latency_lt_15000ms,
        agg.latency_gte_15000ms,
    ]);
    let avg_latency_ms = if requests_total > 0 {
        agg.wait_time_ms / requests_total
    } else {
        0
    };

    let error_rate = if requests_total > 0 {
        (failed_total as f64 / requests_total as f64) * 100.0
    } else {
        0.0
    };

    let providers_enabled = snapshot.providers.iter().filter(|p| p.enabled).count();
    let endpoints_enabled = snapshot
        .endpoints_by_provider
        .values()
        .flatten()
        .filter(|e| e.enabled)
        .count();
    let keys_enabled = snapshot
        .keys_by_provider
        .values()
        .flatten()
        .filter(|k| k.enabled)
        .count();

    let mut endpoints_available = 0;
    let mut keys_available = 0;
    for provider in &snapshot.providers {
        let available_keys = snapshot
            .keys_by_provider
            .get(&provider.id)
            .into_iter()
            .flatten()
            .filter(|key| {
                crate::routing_availability::account(&state, &snapshot, provider, key, None, false)
                    .available
            })
            .count();
        keys_available += available_keys;
        if available_keys > 0 {
            endpoints_available += snapshot
                .endpoints_by_provider
                .get(&provider.id)
                .into_iter()
                .flatten()
                .filter(|endpoint| {
                    endpoint.enabled
                        && state
                            .endpoint_health
                            .snapshot(endpoint.id, util::now_ms())
                            .available
                })
                .count();
        }
    }

    let (healthy, warning, error) =
        crate::routing_availability::health_counts_for_snapshot(&state, &snapshot);
    let server_status = state.system_status.snapshot();

    let payload = serde_json::json!({
        "period": period,
        "series": { "interval_ms": interval_ms, "points": points },
        "window": { "from_ms": from_ms, "to_ms": to_ms },
        "kpis": {
            "requests": requests_total,
            "failed": failed_total,
            "error_rate": error_rate,
            "p95_latency_ms": p95,
            "avg_latency_ms": avg_latency_ms
        },
        "service_health": {
            "providers_enabled": providers_enabled,
            "endpoints_enabled": endpoints_enabled,
            "upstream_keys_enabled": keys_enabled,
            "endpoints_available": endpoints_available,
            "upstream_keys_available": keys_available,
            "healthy": healthy,
            "warning": warning,
            "error": error
        },
        "server_status": server_status,
        "token_usage": {
            "total_tokens": total_tokens,
            "input_tokens": agg.input_tokens,
            "output_tokens": agg.output_tokens,
            "visible_output_tokens": visible_output_tokens,
            "cache_read_input_tokens": agg.cache_read_input_tokens,
            "cache_creation_input_tokens": agg.cache_creation_input_tokens,
            "reasoning_output_tokens": agg.reasoning_output_tokens,
            "usage_observed_requests": agg.usage_observed_requests
        },
        "pricing": {
            "versions": pricing_versions_json,
            "usage_groups": pricing_groups_json,
            "estimated_cost_usd": total_estimated_cost.normalize().to_string(),
            "priced_requests": total_priced_requests,
            "unpriced_requests": total_unpriced_requests,
        },
        "breakdown": {
            "by_model": by_model,
            "by_provider": by_provider,
            "by_api_key": by_api_key_json,
            "model_metrics": model_metrics_json,
            "provider_metrics": provider_metrics_json,
        }
    });

    http::json(StatusCode::OK, &payload)
}

async fn stats_live(_req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let now_ms = util::now_ms();
    let active_sessions: usize = state
        .affinity
        .binding_counts_by_provider(now_ms)
        .values()
        .sum();
    http::json(
        StatusCode::OK,
        &serde_json::json!({
            "metrics": state.metrics.live_snapshot(),
            "active_sessions": active_sessions,
            "process": {
                "rss_bytes": util::process_resident_memory_bytes(),
                "now_ms": now_ms
            }
        }),
    )
}

async fn list_logs(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let page = query_i64(req.uri().query(), "page").unwrap_or(1);
    let page_size = query_i64(req.uri().query(), "page_size").unwrap_or(20);
    let query =
        query_string(req.uri().query(), "query").or_else(|| query_string(req.uri().query(), "q"));
    let model = query_string(req.uri().query(), "model");
    let provider_id = query_i64(req.uri().query(), "provider_id");
    let endpoint_id = query_i64(req.uri().query(), "endpoint_id");
    let upstream_key_id = query_i64(req.uri().query(), "upstream_key_id");
    let api_key_id = query_i64(req.uri().query(), "api_key_id");
    let api_key_log_enabled = match query_string(req.uri().query(), "api_key_log_enabled")
        .as_deref()
    {
        Some("true") | Some("1") => Some(true),
        Some("false") | Some("0") => Some(false),
        Some(_) => return http::json_error(StatusCode::BAD_REQUEST, "invalid api_key_log_enabled"),
        None => None,
    };
    let api_format = query_string(req.uri().query(), "api_format");
    let error_type = query_string(req.uri().query(), "error_type");
    let status_class = query_i64(req.uri().query(), "status_class").map(|value| value as i32);
    let status_filter = match parse_request_log_status_filter(
        query_string(req.uri().query(), "status_filter").as_deref(),
    ) {
        Ok(value) => value,
        Err(message) => return http::json_error(StatusCode::BAD_REQUEST, message),
    };
    let time_from_ms = query_i64(req.uri().query(), "time_from_ms");
    let time_to_ms = query_i64(req.uri().query(), "time_to_ms");
    let duration_ms_min = query_i64(req.uri().query(), "duration_ms_min");
    let duration_ms_max = query_i64(req.uri().query(), "duration_ms_max");
    let total_tokens_min = query_i64(req.uri().query(), "total_tokens_min");
    let total_tokens_max = query_i64(req.uri().query(), "total_tokens_max");
    let usage_observed = match query_string(req.uri().query(), "usage_observed").as_deref() {
        Some("true") | Some("1") => Some(true),
        Some("false") | Some("0") => Some(false),
        Some(_) => return http::json_error(StatusCode::BAD_REQUEST, "invalid usage_observed"),
        None => None,
    };
    let reasoning_output_tokens_min = query_i64(req.uri().query(), "reasoning_output_tokens_min");
    let reasoning_output_tokens_max = query_i64(req.uri().query(), "reasoning_output_tokens_max");
    let cache_read_input_tokens_min = query_i64(req.uri().query(), "cache_read_input_tokens_min");
    let cache_read_input_tokens_max = query_i64(req.uri().query(), "cache_read_input_tokens_max");
    let cache_creation_input_tokens_min =
        query_i64(req.uri().query(), "cache_creation_input_tokens_min");
    let cache_creation_input_tokens_max =
        query_i64(req.uri().query(), "cache_creation_input_tokens_max");

    if let Some(format) = api_format.as_deref()
        && !matches!(
            format,
            "chat_completions" | "responses" | "messages" | "gemini"
        )
    {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid api_format");
    }
    if let Some(status_class) = status_class
        && !(1..=5).contains(&status_class)
    {
        return http::json_error(StatusCode::BAD_REQUEST, "invalid status_class");
    }
    if let (Some(from_ms), Some(to_ms)) = (time_from_ms, time_to_ms)
        && from_ms > to_ms
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "time_from_ms must be <= time_to_ms",
        );
    }
    if let (Some(min_ms), Some(max_ms)) = (duration_ms_min, duration_ms_max)
        && min_ms > max_ms
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "duration_ms_min must be <= duration_ms_max",
        );
    }
    if let (Some(min_tokens), Some(max_tokens)) = (total_tokens_min, total_tokens_max)
        && min_tokens > max_tokens
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "total_tokens_min must be <= total_tokens_max",
        );
    }
    if let (Some(min_tokens), Some(max_tokens)) =
        (reasoning_output_tokens_min, reasoning_output_tokens_max)
        && min_tokens > max_tokens
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "reasoning_output_tokens_min must be <= reasoning_output_tokens_max",
        );
    }
    if let (Some(min_tokens), Some(max_tokens)) =
        (cache_read_input_tokens_min, cache_read_input_tokens_max)
        && min_tokens > max_tokens
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "cache_read_input_tokens_min must be <= cache_read_input_tokens_max",
        );
    }
    if let (Some(min_tokens), Some(max_tokens)) = (
        cache_creation_input_tokens_min,
        cache_creation_input_tokens_max,
    ) && min_tokens > max_tokens
    {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "cache_creation_input_tokens_min must be <= cache_creation_input_tokens_max",
        );
    }

    let filter = RequestLogFilter {
        query,
        model,
        provider_id,
        endpoint_id,
        upstream_key_id,
        api_key_id,
        api_key_log_enabled,
        api_format,
        error_type,
        status_class,
        status_filter,
        time_from_ms,
        time_to_ms,
        duration_ms_min,
        duration_ms_max,
        total_tokens_min,
        total_tokens_max,
        usage_observed,
        reasoning_output_tokens_min,
        reasoning_output_tokens_max,
        cache_read_input_tokens_min,
        cache_read_input_tokens_max,
        cache_creation_input_tokens_min,
        cache_creation_input_tokens_max,
    };

    match state.db.list_request_logs(page, page_size, &filter).await {
        Ok(rows) => {
            let mut price_version_ids = rows
                .iter()
                .filter_map(|row| row.price_version_id)
                .collect::<Vec<_>>();
            price_version_ids.sort_unstable();
            price_version_ids.dedup();
            let versions = match state
                .caches
                .query
                .get_or_load_price_versions(&state.db, &price_version_ids)
                .await
            {
                Ok(versions) => versions,
                Err(error) => {
                    return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
                }
            };
            let cards_by_id = versions
                .into_iter()
                .map(|version| (version.id, version.card))
                .collect::<HashMap<_, _>>();
            let provider_multipliers = match state
                .caches
                .upstream
                .get(&state.db, &state.config.master_key)
                .await
            {
                Ok(snapshot) => snapshot.cost_multipliers(),
                Err(error) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
            };
            let payload = rows
                .into_iter()
                .map(|row| request_log_to_json(row, &cards_by_id, &provider_multipliers))
                .collect::<Vec<_>>();
            http::json(StatusCode::OK, &payload)
        }
        Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn request_log_to_json(
    row: crate::types::RequestLogRow,
    cards_by_id: &HashMap<i64, crate::pricing::PriceCard>,
    provider_multipliers: &HashMap<i64, rust_decimal::Decimal>,
) -> Value {
    let price_version_id = row.price_version_id;
    let tier_index = row.price_tier_index;
    let multiplier = row
        .provider_id
        .and_then(|pid| provider_multipliers.get(&pid).copied());
    let mut value = serde_json::to_value(row).unwrap_or(Value::Null);
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    object.remove("price_version_id");
    object.remove("price_tier_index");
    let pricing = price_version_id.map(|version_id| {
        let card = cards_by_id
            .get(&version_id)
            .map(|c| c.scaled(multiplier).to_json());
        serde_json::json!({
            "price_version_id": version_id,
            "tier_index": tier_index,
            "cost_multiplier": multiplier.map(|d| d.normalize().to_string()),
            "card": card,
        })
    });
    object.insert("pricing".to_string(), pricing.unwrap_or(Value::Null));
    value
}

fn api_key_to_json(
    k: &ApiKeyAuth,
    usage: crate::api_key_usage::ApiKeyUsage,
    window_usage: crate::api_key_usage::ApiKeyWindowSpend,
) -> Value {
    let policy_reached = k.policy_limits.reached_window(&window_usage).is_some();
    serde_json::json!({
        "id": k.id,
        "name": k.name,
        "created_at_ms": k.created_at_ms,
        "usage_limit": k.usage_limit,
        "policy_limits": (!k.policy_limits.is_empty()).then_some(k.policy_limits),
        "window_usage": window_usage,
        "lifetime_usage": usage,
        "usage_limit_reached": k.usage_limit.is_some_and(|limit| limit.reached(&usage)) || policy_reached,
        "enabled": k.enabled,
        "expires_at_ms": k.expires_at_ms,
        "log_enabled": k.log_enabled,
        "allowed_provider_ids": k.allowed_provider_ids,
        "provider_groups": k.provider_groups
    })
}

fn provider_to_json(
    p: &UpstreamProvider,
    groups: &[crate::types::ProviderGroupMembership],
    health: ProviderHealthView,
    runtime: crate::provider_runtime::ProviderRuntimeView,
    affinity_sessions: usize,
) -> Value {
    serde_json::json!({
        "id": p.id,
        "name": p.name,
        "provider_type": p.provider_type,
        "enabled": p.enabled,
        "priority": p.priority,
        "weight": p.weight,
        "supports_include_usage": p.supports_include_usage,
        "websocket_enabled": p.websocket_enabled,
        "beta_features": p.beta_features,
        "request_overrides": p.request_overrides,
        "key_selection_strategy": p.key_selection_strategy,
        "proxy_url": p.proxy_url.as_deref().map(crate::upstream::mask_proxy_url),
        "cost_multiplier": p.cost_multiplier.map(|d| d.normalize().to_string()),
        "groups": groups,
        "max_attempts": p.max_attempts,
        "max_concurrency": p.max_concurrency,
        "circuit_breaker_enabled": p.circuit_breaker_enabled,
        "circuit_breaker_failure_threshold": p.circuit_breaker_failure_threshold,
        "circuit_breaker_open_ms": p.circuit_breaker_open_ms,
        "circuit_breaker_half_open_success_threshold": p.circuit_breaker_half_open_success_threshold,
        "health": health,
        "runtime": runtime,
        "affinity_sessions": affinity_sessions
        ,"default_base_url": if p.provider_type == crate::codex_oauth::PROVIDER_TYPE {
            Some(crate::codex_oauth::DEFAULT_BASE_URL)
        } else if p.provider_type == "anthropic" {
            Some("https://api.anthropic.com")
        } else if p.provider_type == crate::gemini::PROVIDER_TYPE {
            Some(crate::gemini::DEFAULT_BASE_URL)
        } else {
            None
        }
    })
}

fn is_valid_provider_type(provider_type: &str) -> bool {
    ALLOWED_PROVIDER_TYPES.contains(&provider_type)
}

fn parse_cost_multiplier_value(value: &Value) -> Result<Option<rust_decimal::Decimal>, String> {
    use std::str::FromStr;
    let raw_str = match value {
        Value::Null => return Ok(None),
        Value::Number(num) => num.to_string(),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            trimmed.to_string()
        }
        _ => return Err("cost_multiplier must be a positive number".to_string()),
    };
    let parsed = rust_decimal::Decimal::from_str(&raw_str)
        .map_err(|_| "cost_multiplier must be a valid decimal number".to_string())?;
    let max = rust_decimal::Decimal::from(100);
    if parsed <= rust_decimal::Decimal::ZERO || parsed > max {
        return Err("cost_multiplier must be greater than 0 and at most 100".to_string());
    }
    if parsed == rust_decimal::Decimal::ONE {
        Ok(None)
    } else {
        Ok(Some(parsed.normalize()))
    }
}

fn is_valid_key_selection_strategy(value: &str) -> bool {
    matches!(
        value,
        "round_robin" | "sticky_round_robin" | "ordered" | "weighted" | "quota_priority"
    )
}

fn normalize_beta_features(features: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for feature in features {
        let feature = feature.trim();
        if !matches!(feature, BETA_FEATURE_RESPONSES_HTTP_TO_WS) {
            continue;
        }
        if out.iter().any(|existing| existing == feature) {
            continue;
        }
        out.push(feature.to_string());
    }
    out
}

fn model_alias_to_json(alias: &ModelAlias, targets: Vec<ModelAliasTarget>) -> Value {
    serde_json::json!({
        "id": alias.id,
        "name": alias.name,
        "enabled": alias.enabled,
        "mode": alias.mode,
        "created_at_ms": alias.created_at_ms,
        "updated_at_ms": alias.updated_at_ms,
        "targets": targets,
    })
}

fn is_valid_alias_mode(value: &str) -> bool {
    matches!(value, "ordered" | "weighted")
}

fn endpoint_to_json(e: &UpstreamEndpoint, health: EndpointHealthView) -> Value {
    serde_json::json!({
        "id": e.id,
        "provider_id": e.provider_id,
        "name": e.name,
        "base_url": e.base_url,
        "enabled": e.enabled,
        "priority": e.priority,
        "weight": e.weight,
        "health": health
    })
}

fn upstream_key_to_json(
    k: &UpstreamKeyMeta,
    health: UpstreamKeyHealthView,
    quota: crate::provider_runtime::QuotaRuntimeView,
    is_codex_oauth: bool,
    codex_oauth: Option<&crate::codex_oauth::CodexOAuthAccountView>,
    secret_masked: Option<&str>,
    usage: Option<&Value>,
) -> Value {
    serde_json::json!({
        "id": k.id,
        "provider_id": k.provider_id,
        "name": k.name,
        "secret_masked": secret_masked,
        "enabled": k.enabled,
        "priority": k.priority,
        "weight": k.weight,
        "auth_kind": if is_codex_oauth { "codex_oauth" } else { "api_key" },
        "codex_oauth": if is_codex_oauth {
            codex_oauth.map_or_else(
                || serde_json::json!({
                    "upstream_key_id": k.id,
                    "provider_id": k.provider_id,
                    "email_masked": Value::Null,
                    "account_id_suffix": Value::Null,
                    "plan_type": Value::Null,
                    "token_expires_at_ms": Value::Null,
                    "last_refresh_at_ms": Value::Null,
                    "auth_status": "reauth_required",
                    "last_error": "legacy OAuth credential requires device login",
                    "quota": Value::Null,
                    "quota_checked_at_ms": Value::Null,
                }),
                |account| serde_json::json!(account),
            )
        } else {
            Value::Null
        },
        "health": health,
        "quota": quota,
        "usage": usage.cloned().unwrap_or(Value::Null),
    })
}

fn approximate_p95_latency_ms(buckets: &[i64; 6]) -> Option<i64> {
    let total: i64 = buckets.iter().sum();
    if total <= 0 {
        return None;
    }
    let target = ((total as f64) * 0.95).ceil() as i64;
    let mut seen = 0_i64;
    let bounds = [500_i64, 1_000, 2_000, 5_000, 15_000, 15_000];
    for (idx, count) in buckets.iter().enumerate() {
        seen += *count;
        if seen >= target {
            return Some(bounds[idx]);
        }
    }
    Some(15_000)
}

fn parse_id_suffix(path: &str, prefix: &str) -> Option<i64> {
    let rest = path.strip_prefix(prefix)?;
    let rest = rest.trim_matches('/');
    // If there are more segments (like /endpoints), ignore here.
    let id_str = rest.split('/').next()?;
    id_str.parse::<i64>().ok()
}

fn parse_provider_id_with_suffix(path: &str, suffix: &str) -> Option<i64> {
    // /api/v1/providers/{id}{suffix}
    let rest = path.strip_prefix("/api/v1/providers/")?;
    let rest = rest.strip_suffix(suffix)?;
    let rest = rest.trim_matches('/');
    rest.parse::<i64>().ok()
}

fn parse_provider_id_with_prefix_and_suffix(path: &str, prefix: &str, suffix: &str) -> Option<i64> {
    let rest = path.strip_prefix(prefix)?;
    let rest = rest.strip_suffix(suffix)?;
    let rest = rest.trim_matches('/');
    rest.parse::<i64>().ok()
}

fn query_i64(q: Option<&str>, key: &str) -> Option<i64> {
    let q = q?;
    for part in q.split('&') {
        let mut it = part.splitn(2, '=');
        let k = it.next()?.trim();
        let v = it.next().unwrap_or("").trim();
        if k == key && !v.is_empty() {
            return v.parse::<i64>().ok();
        }
    }
    None
}

fn query_string(q: Option<&str>, key: &str) -> Option<String> {
    fn decode_query_value(raw: &str) -> String {
        fn from_hex(byte: u8) -> Option<u8> {
            match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            }
        }

        let bytes = raw.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < bytes.len() => {
                    let hi = from_hex(bytes[i + 1]);
                    let lo = from_hex(bytes[i + 2]);
                    if let (Some(hi), Some(lo)) = (hi, lo) {
                        out.push((hi << 4) | lo);
                        i += 3;
                    } else {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
                byte => {
                    out.push(byte);
                    i += 1;
                }
            }
        }

        String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(&e.into_bytes()).into_owned())
    }

    let q = q?;
    for part in q.split('&') {
        let mut it = part.splitn(2, '=');
        let k = it.next()?.trim();
        let v = it.next().unwrap_or("").trim();
        if k == key && !v.is_empty() {
            return Some(decode_query_value(v));
        }
    }
    None
}

fn generate_api_key_plaintext() -> String {
    let mut bytes = [0u8; 24];
    fastrand::fill(&mut bytes);
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    format!("cg_{}", raw)
}

pub(crate) async fn validate_allowed_upstreams(
    state: &SharedState,
    ids: &[i64],
) -> Result<(), Box<HttpResponse>> {
    let providers = state.db.list_upstream_providers().await.map_err(|e| {
        Box::new(http::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            e.to_string(),
        ))
    })?;
    if ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
        || ids.iter().any(|id| !providers.iter().any(|p| p.id == *id))
    {
        return Err(Box::new(http::json_error(
            StatusCode::BAD_REQUEST,
            "allowed_provider_ids must contain unique existing upstream IDs",
        )));
    }
    Ok(())
}
async fn sync_legacy_provider_route(
    state: &SharedState,
    id: i64,
    priority: i32,
    weight: i32,
    legacy_weighted: bool,
) -> Result<(), Box<HttpResponse>> {
    state
        .db
        .update_default_route_target(id, priority, weight, legacy_weighted)
        .await
        .map_err(|e| {
            Box::new(http::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ))
        })?;
    state
        .db
        .refresh_compat_authorizations()
        .await
        .map_err(|e| {
            Box::new(http::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ))
        })?;
    state.caches.api_keys.invalidate_all();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::{CONNECTION, CONTENT_TYPE};

    #[test]
    fn stats_series_fills_empty_buckets_and_keeps_summary_consistent() {
        let midnight = 1_787_068_800_000;
        let observed = crate::types::StatsOverviewAggRow {
            request_success: 1,
            input_tokens: 10,
            output_tokens: 5,
            usage_observed_requests: 1,
            ..Default::default()
        };
        let missing = crate::types::StatsOverviewAggRow {
            request_failed: 1,
            ..Default::default()
        };
        let (sum, points) = stats_series_points(
            midnight + 123,
            midnight + 2 * MILLIS_PER_HOUR + 456,
            MILLIS_PER_HOUR,
            vec![
                (midnight, observed),
                (midnight + 2 * MILLIS_PER_HOUR, missing),
            ],
        );
        assert_eq!(points.len(), 3);
        assert_eq!(points[1]["request_success"], 0);
        assert_eq!(points[2]["usage_observed_requests"], 0);
        assert_eq!(
            sum.request_success + sum.request_failed,
            points
                .iter()
                .map(|p| p["request_success"].as_i64().unwrap()
                    + p["request_failed"].as_i64().unwrap())
                .sum::<i64>()
        );
        assert_eq!(sum.input_tokens, 10);
        assert_eq!(sum.usage_observed_requests, 1);
    }

    #[test]
    fn stats_series_empty_window_has_zero_buckets_and_no_latency() {
        let (sum, points) = stats_series_points(0, 3_600_000, MILLIS_PER_HOUR, Vec::new());
        assert_eq!(points.len(), 2);
        assert_eq!(sum, crate::types::StatsOverviewAggRow::default());
        assert_eq!(approximate_p95_latency_ms(&[0; 6]), None);
    }

    #[test]
    fn stats_window_today_should_start_at_asia_shanghai_midnight() {
        let now_ms = 1_787_076_000_000; // 2026-08-19 02:00:00 +08:00
        let expected_start_ms = 1_787_068_800_000; // 2026-08-19 00:00:00 +08:00

        assert_eq!(
            stats_window("today", now_ms),
            Some((expected_start_ms, now_ms))
        );
    }

    #[test]
    fn stats_window_today_should_handle_asia_shanghai_date_before_utc_midnight() {
        let now_ms = 1_787_072_400_000; // 2026-08-19 01:00:00 +08:00
        let expected_start_ms = 1_787_068_800_000; // 2026-08-19 00:00:00 +08:00

        assert_eq!(
            stats_window("today", now_ms),
            Some((expected_start_ms, now_ms))
        );
    }

    #[test]
    fn stats_window_7h_should_use_exact_rolling_window() {
        let now_ms = 1_787_100_000_000;

        assert_eq!(
            stats_window("7h", now_ms),
            Some((now_ms - 7 * MILLIS_PER_HOUR, now_ms))
        );
    }

    #[test]
    fn stats_window_this_month_and_custom_date_range_use_shanghai_boundaries() {
        // 2026-08-19 02:00:00 +08:00
        let now_ms = 1_787_076_000_000;
        let (month_start, month_end) = stats_window("this_month", now_ms).expect("this_month");
        assert_eq!(month_end, now_ms);
        // 2026-08-01 00:00:00 +08:00 = 2026-07-31 16:00:00 UTC
        assert_eq!(month_start, 1_785_513_600_000);

        let (from_ms, to_ms) = resolve_stats_overview_window(
            Some("period=custom&start_date=2026-08-10&end_date=2026-08-12"),
            "custom",
            now_ms,
        )
        .expect("custom range");
        assert_eq!(to_ms - from_ms + 1, 3 * MILLIS_PER_DAY);

        assert!(
            resolve_stats_overview_window(
                Some("period=custom&start_date=2026-08-15&end_date=2026-08-10"),
                "custom",
                now_ms
            )
            .is_err()
        );
    }

    #[test]
    fn provider_routing_validation_should_accept_boundary_values() {
        assert_eq!(validate_provider_routing(Some(0), Some(1)), Ok(()));
    }

    #[test]
    fn provider_routing_validation_should_reject_negative_priority() {
        assert_eq!(
            validate_provider_routing(Some(-1), Some(1)),
            Err("priority must be greater than or equal to 0")
        );
    }

    #[test]
    fn provider_routing_validation_should_reject_zero_weight() {
        assert_eq!(
            validate_provider_routing(Some(0), Some(0)),
            Err("weight must be greater than or equal to 1")
        );
    }

    #[test]
    fn provider_routing_validation_should_ignore_omitted_patch_fields() {
        assert_eq!(validate_provider_routing(None, None), Ok(()));
    }

    #[test]
    fn nullable_provider_concurrency_should_distinguish_missing_and_null() {
        let missing: PatchProviderReq =
            serde_json::from_value(serde_json::json!({})).expect("missing field");
        let cleared: PatchProviderReq =
            serde_json::from_value(serde_json::json!({ "max_concurrency": null }))
                .expect("nullable field");
        let limited: PatchProviderReq =
            serde_json::from_value(serde_json::json!({ "max_concurrency": 12 }))
                .expect("numeric field");

        assert_eq!(missing.max_concurrency, None);
        assert_eq!(cleared.max_concurrency, Some(None));
        assert_eq!(limited.max_concurrency, Some(Some(12)));
    }

    #[test]
    fn price_api_should_require_all_token_rates() {
        let price_data = serde_json::json!({
            "schema_version": 2,
            "unit": "usd_per_million_tokens",
            "base": {
                "input": "1",
                "output": "2",
                "cache_read": null,
                "cache_write": "0"
            },
            "tiers": []
        });

        assert_eq!(
            validate_complete_price_data(&price_data).unwrap_err(),
            "base.cache_read must have a price; use 0 when that token category is free"
        );
    }

    #[test]
    fn price_api_should_accept_explicit_zero_for_free_token_rates() {
        let price_data = serde_json::json!({
            "schema_version": 2,
            "unit": "usd_per_million_tokens",
            "base": {
                "input": "1",
                "output": "2",
                "cache_read": "0",
                "cache_write": "0"
            },
            "tiers": []
        });

        assert!(validate_complete_price_data(&price_data).is_ok());
    }

    #[test]
    fn provider_delete_path_should_accept_exact_provider_id() {
        assert_eq!(
            parse_provider_id_with_suffix("/api/v1/providers/42", ""),
            Some(42)
        );
    }

    #[test]
    fn provider_delete_path_should_reject_nested_provider_resource() {
        assert_eq!(
            parse_provider_id_with_suffix("/api/v1/providers/42/endpoints", ""),
            None
        );
    }

    #[test]
    fn codex_oauth_callback_path_extracts_only_exact_session_resource() {
        assert_eq!(
            parse_codex_oauth_session_id(
                "/api/v1/codex-oauth/sessions/session-123/callback",
                "/callback"
            ),
            Some("session-123")
        );
        assert_eq!(
            parse_codex_oauth_session_id(
                "/api/v1/codex-oauth/sessions/session-123/callback/extra",
                "/callback"
            ),
            None
        );
        assert_eq!(
            parse_codex_oauth_session_id("/api/v1/codex-oauth/sessions/session-123/callback", ""),
            None
        );
    }

    #[test]
    fn codex_oauth_start_request_keeps_device_default_and_accepts_browser_flow() {
        let legacy: StartCodexOAuthSessionReq =
            serde_json::from_value(serde_json::json!({ "replace_key_id": null }))
                .expect("legacy request");
        assert_eq!(
            legacy.flow.unwrap_or_default(),
            crate::codex_oauth::CodexOAuthFlow::Device
        );
        let browser: StartCodexOAuthSessionReq = serde_json::from_value(serde_json::json!({
            "replace_key_id": 42,
            "flow": "browser"
        }))
        .expect("browser request");
        assert_eq!(
            browser.flow,
            Some(crate::codex_oauth::CodexOAuthFlow::Browser)
        );
    }

    #[test]
    fn log_columns_should_merge_legacy_usage_columns_into_usage_cell() {
        let columns = vec![
            "time".to_string(),
            "input_tokens".to_string(),
            "cache_read".to_string(),
            "model".to_string(),
        ];

        assert_eq!(
            normalize_log_visible_columns(&columns),
            Ok(vec![
                "time".to_string(),
                "total_tokens".to_string(),
                "model".to_string(),
            ])
        );
    }

    #[test]
    fn model_columns_should_accept_catalog_prices_and_legacy_widths() {
        let widths = HashMap::from([
            ("provider".to_string(), 128),
            ("alias".to_string(), 190),
            ("provider_count".to_string(), 104),
            ("input_price".to_string(), 152),
            ("output_price".to_string(), 152),
        ]);
        assert_eq!(validate_column_widths(&widths, &MODEL_COLUMN_IDS), Ok(()));
    }

    #[test]
    fn model_columns_should_reject_unknown_width_keys() {
        let widths = HashMap::from([("future_column".to_string(), 120)]);
        assert_eq!(
            validate_column_widths(&widths, &MODEL_COLUMN_IDS),
            Err("column widths contain an unknown column")
        );
    }

    #[test]
    fn column_widths_should_reject_unknown_columns() {
        let widths = HashMap::from([("future_column".to_string(), 120)]);

        assert_eq!(
            validate_column_widths(&widths, &LOG_COLUMN_IDS),
            Err("column widths contain an unknown column")
        );
    }

    #[test]
    fn column_widths_should_reject_values_outside_bounds() {
        let widths = HashMap::from([("time".to_string(), 48)]);

        assert_eq!(
            validate_column_widths(&widths, &LOG_COLUMN_IDS),
            Err("column width must be between 64 and 640")
        );
    }

    #[tokio::test]
    async fn upstream_error_passthrough_should_preserve_status_and_body() {
        let response = Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(
                br#"{"error":"authentication failed"}"#,
            )))
            .expect("response");

        let response = passthrough_upstream_response(response);
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();

        assert_eq!(
            (status, body),
            (
                StatusCode::UNAUTHORIZED,
                Bytes::from_static(br#"{"error":"authentication failed"}"#),
            )
        );
    }

    #[tokio::test]
    async fn upstream_error_passthrough_should_filter_unsafe_headers() {
        let response = Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header("x-request-id", "req-upstream")
            .header(SET_COOKIE, "session=unsafe")
            .header(CONNECTION, "keep-alive, x-remove-me")
            .header("keep-alive", "timeout=5")
            .header("x-remove-me", "unsafe")
            .body(Full::new(Bytes::new()))
            .expect("response");

        let response = passthrough_upstream_response(response);

        assert_eq!(
            (
                response.headers().get("x-request-id"),
                response.headers().get(SET_COOKIE),
                response.headers().get(CONNECTION),
                response.headers().get("keep-alive"),
                response.headers().get("x-remove-me"),
            ),
            (
                Some(&"req-upstream".parse().expect("header")),
                None,
                None,
                None,
                None
            )
        );
    }

    #[test]
    fn mask_upstream_secret_never_exposes_plaintext() {
        assert_eq!(mask_upstream_secret("abc"), "••••");
        assert_eq!(mask_upstream_secret("12345"), "••••");
        let medium = mask_upstream_secret("bad-key");
        assert_eq!(medium, "••••key");
        assert!(!medium.contains("bad-key"));
        let long = mask_upstream_secret("sk-proj-1234567890abcd");
        assert_eq!(long, "sk-p••••abcd");
        assert!(!long.contains("1234567890"));
    }

    #[test]
    fn next_auto_key_name_avoids_existing_collisions() {
        let mut names = std::collections::HashSet::from(["Key 1".to_string(), "Key 2".to_string()]);
        let mut counter = 0;
        assert_eq!(next_auto_key_name(&mut names, "Key", &mut counter), "Key 3");
        assert_eq!(next_auto_key_name(&mut names, "Key", &mut counter), "Key 4");
        assert_eq!(next_auto_key_name(&mut names, "   ", &mut counter), "Key 5");
    }

    #[test]
    fn request_log_status_filter_parser_accepts_known_modes_and_rejects_unknown() {
        assert_eq!(parse_request_log_status_filter(None), Ok(None));
        assert_eq!(parse_request_log_status_filter(Some("  ")), Ok(None));
        assert_eq!(
            parse_request_log_status_filter(Some("anomaly")),
            Ok(Some(RequestLogStatusFilter::Anomaly))
        );
        assert_eq!(
            parse_request_log_status_filter(Some("2xx_anomaly")),
            Ok(Some(RequestLogStatusFilter::StreamAnomaly2xx))
        );
        assert_eq!(
            parse_request_log_status_filter(Some("unknown")),
            Err("invalid status_filter")
        );
    }

    #[test]
    fn normalize_model_id_list_trims_sorts_and_deduplicates() {
        assert_eq!(
            normalize_model_id_list(vec![
                " gpt-5.4 ".to_string(),
                "".to_string(),
                "claude-sonnet-4-5".to_string(),
                "gpt-5.4".to_string(),
                "   ".to_string(),
            ]),
            vec!["claude-sonnet-4-5".to_string(), "gpt-5.4".to_string()]
        );
    }

    #[test]
    fn sync_and_preview_model_requests_accept_snake_and_camel_case() {
        let legacy: SyncProviderModelsReq = serde_json::from_str("{}").expect("empty sync body");
        assert!(legacy.selected_models.is_none());
        assert!(legacy.remote_models.is_none());

        let selective: SyncProviderModelsReq = serde_json::from_value(serde_json::json!({
            "selectedModels": ["gpt-5.4"],
            "remoteModels": ["gpt-5.4", "gpt-5.4-mini"]
        }))
        .expect("selective sync body");
        assert_eq!(selective.selected_models, Some(vec!["gpt-5.4".to_string()]));
        assert_eq!(
            selective.remote_models,
            Some(vec!["gpt-5.4".to_string(), "gpt-5.4-mini".to_string()])
        );

        let preview: PreviewUpstreamModelsReq = serde_json::from_value(serde_json::json!({
            "providerType": "openai_compatible",
            "endpoints": ["https://api.example.com/v1"],
            "keys": ["sk-test"]
        }))
        .expect("preview draft body");
        assert_eq!(preview.provider_type, "openai_compatible");
        assert_eq!(preview.endpoints, vec!["https://api.example.com/v1"]);
        assert_eq!(preview.keys, vec!["sk-test"]);
    }
}
