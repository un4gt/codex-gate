use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use hyper::body::Incoming;
use hyper::{Request, StatusCode};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::db::ProviderBundle;
use crate::db::upstream_config::{
    RoutePolicy, RouteTarget, UpstreamRequestOptions, is_valid_wildcard_model_name,
    normalize_target_upstream_model,
};
use crate::http::{self, HttpResponse};
use crate::pricing::PriceCard;
use crate::request_overrides::RequestOverrides;
use crate::state::SharedState;
use crate::types::{UpstreamEndpoint, UpstreamKey, UpstreamProvider};
use crate::upstream_url;
use crate::util;

pub const BACKUP_SCHEMA_VERSION: u32 = 1;

const ALLOWED_PROVIDER_TYPES: &[&str] = &[
    "openai",
    "openai_compatible",
    "openai_compatible_responses",
    "openai_codex_oauth",
    "anthropic",
    "gemini",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigBackupDocument {
    pub schema_version: u32,
    #[serde(default)]
    pub exported_at_ms: i64,
    #[serde(default)]
    pub include_secrets: bool,
    #[serde(default)]
    pub runtime_settings: Map<String, Value>,
    #[serde(default)]
    pub upstreams: Vec<BackupUpstream>,
    #[serde(default)]
    pub route_policies: Vec<BackupRoutePolicy>,
    #[serde(default)]
    pub prices: Vec<BackupPrice>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupUpstream {
    pub name: String,
    pub provider_type: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub supports_include_usage: bool,
    #[serde(default)]
    pub websocket_enabled: bool,
    #[serde(default)]
    pub beta_features: Vec<String>,
    #[serde(default)]
    pub request_overrides: RequestOverrides,
    #[serde(default = "default_strategy")]
    pub key_selection_strategy: String,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i32,
    #[serde(default)]
    pub max_concurrency: Option<i32>,
    #[serde(default)]
    pub request_timeout_ms: Option<u64>,
    #[serde(default = "default_true")]
    pub endpoint_failover: bool,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub cost_multiplier: Option<String>,
    #[serde(default = "default_true")]
    pub circuit_breaker_enabled: bool,
    #[serde(default = "default_cb_threshold")]
    pub circuit_breaker_failure_threshold: i32,
    #[serde(default = "default_cb_open_ms")]
    pub circuit_breaker_open_ms: i64,
    #[serde(default = "default_cb_half_open")]
    pub circuit_breaker_half_open_success_threshold: i32,
    #[serde(default)]
    pub endpoints: Vec<BackupEndpoint>,
    #[serde(default)]
    pub keys: Vec<BackupKey>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupEndpoint {
    pub name: String,
    pub base_url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_weight")]
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupKey {
    pub name: String,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_weight")]
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupRouteTarget {
    pub provider_name: String,
    #[serde(default)]
    pub upstream_model: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_weight")]
    pub weight: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupRoutePolicy {
    pub model_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub mode: String,
    #[serde(default = "default_true")]
    pub sticky: bool,
    #[serde(default = "default_true")]
    pub failover: bool,
    #[serde(default)]
    pub model_fallback: bool,
    #[serde(default)]
    pub targets: Vec<BackupRouteTarget>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupPrice {
    #[serde(default)]
    pub provider_name: Option<String>,
    pub model_name: String,
    pub price_data: Value,
}

#[derive(Debug, Deserialize)]
struct RestoreConfigReq {
    #[serde(default)]
    dry_run: bool,
    backup: ConfigBackupDocument,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct RestoreSummary {
    pub dry_run: bool,
    pub runtime_settings_updated: usize,
    pub upstreams_created: usize,
    pub upstreams_updated: usize,
    pub endpoints_added: usize,
    pub keys_added: usize,
    pub routes_saved: usize,
    pub prices_upserted: usize,
    pub warnings: Vec<String>,
}

fn default_true() -> bool {
    true
}
fn default_strategy() -> String {
    "round_robin".to_string()
}
fn default_max_attempts() -> i32 {
    2
}
fn default_cb_threshold() -> i32 {
    3
}
fn default_cb_open_ms() -> i64 {
    30_000
}
fn default_cb_half_open() -> i32 {
    2
}
fn default_priority() -> i32 {
    100
}
fn default_weight() -> i32 {
    1
}

fn parse_include_secrets(query: Option<&str>) -> bool {
    let Some(q) = query else {
        return false;
    };
    for part in q.split('&') {
        let mut it = part.splitn(2, '=');
        let k = it.next().unwrap_or("").trim();
        let v = it.next().unwrap_or("").trim();
        if k == "include_secrets" {
            return matches!(v, "1" | "true" | "yes");
        }
    }
    false
}

pub async fn export_backup(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let include_secrets = parse_include_secrets(req.uri().query());
    match build_backup_document(&state, include_secrets).await {
        Ok(doc) => http::json(StatusCode::OK, &doc),
        Err(err) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

pub async fn build_backup_document(
    state: &SharedState,
    include_secrets: bool,
) -> Result<ConfigBackupDocument, String> {
    let snap = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await?;
    let policies = state.db.route_policies().await.map_err(|e| e.to_string())?;
    let prices = state
        .db
        .list_latest_model_prices()
        .await
        .map_err(|e| e.to_string())?;

    let rt = state.runtime_settings.snapshot();
    let mut runtime_settings = Map::new();
    runtime_settings.insert(
        "inject_include_usage".into(),
        Value::Bool(rt.inject_include_usage),
    );
    runtime_settings.insert(
        "encrypted_content_recovery".into(),
        Value::Bool(rt.encrypted_content_recovery),
    );
    runtime_settings.insert(
        "endpoint_selector_strategy".into(),
        Value::String(format!("{:?}", rt.endpoint_selector_strategy).to_ascii_lowercase()),
    );
    runtime_settings.insert(
        "usage_capture_bytes".into(),
        Value::from(rt.usage_capture_bytes as u64),
    );
    runtime_settings.insert(
        "usage_capture_tail_bytes".into(),
        Value::from(rt.usage_capture_tail_bytes as u64),
    );
    runtime_settings.insert(
        "request_log_retention_days".into(),
        Value::from(rt.request_log_retention_days),
    );
    runtime_settings.insert(
        "stats_daily_retention_days".into(),
        Value::from(rt.stats_daily_retention_days),
    );
    let proxy_val = match rt.outbound_proxy_url.as_deref() {
        Some(url) if include_secrets => Value::String(url.to_string()),
        Some(url) => Value::String(crate::upstream::mask_proxy_url(url)),
        None => Value::String(String::new()),
    };
    runtime_settings.insert("outbound_proxy_url".into(), proxy_val);

    let provider_name_by_id: HashMap<i64, String> = snap
        .providers
        .iter()
        .map(|p| (p.id, p.name.clone()))
        .collect();

    let mut upstreams = Vec::with_capacity(snap.providers.len());
    for p in &snap.providers {
        let is_oauth = p.provider_type == crate::codex_oauth::PROVIDER_TYPE;
        let endpoints = snap
            .endpoints_by_provider
            .get(&p.id)
            .map(|list| {
                list.iter()
                    .map(|ep| BackupEndpoint {
                        name: ep.name.clone(),
                        base_url: ep.base_url.clone(),
                        enabled: ep.enabled,
                        priority: ep.priority,
                        weight: ep.weight,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let keys = if is_oauth {
            Vec::new()
        } else {
            snap.keys_by_provider
                .get(&p.id)
                .map(|list| {
                    list.iter()
                        .map(|k| BackupKey {
                            name: k.name.clone(),
                            secret: include_secrets.then(|| k.secret.clone()),
                            enabled: k.enabled,
                            priority: k.priority,
                            weight: k.weight,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let proxy_url = p.proxy_url.as_deref().map(|url| {
            if include_secrets {
                url.to_string()
            } else {
                crate::upstream::mask_proxy_url(url)
            }
        });
        upstreams.push(BackupUpstream {
            name: p.name.clone(),
            provider_type: p.provider_type.clone(),
            enabled: p.enabled,
            supports_include_usage: p.supports_include_usage,
            websocket_enabled: p.websocket_enabled,
            beta_features: p.beta_features.clone(),
            request_overrides: p.request_overrides.clone(),
            key_selection_strategy: p.key_selection_strategy.clone(),
            max_attempts: p.max_attempts,
            max_concurrency: p.max_concurrency,
            request_timeout_ms: p.request_timeout_ms,
            endpoint_failover: p.endpoint_failover,
            proxy_url,
            cost_multiplier: p.cost_multiplier.map(|d| d.normalize().to_string()),
            circuit_breaker_enabled: p.circuit_breaker_enabled,
            circuit_breaker_failure_threshold: p.circuit_breaker_failure_threshold,
            circuit_breaker_open_ms: p.circuit_breaker_open_ms,
            circuit_breaker_half_open_success_threshold: p
                .circuit_breaker_half_open_success_threshold,
            endpoints,
            keys,
        });
    }

    let mut route_policies: Vec<BackupRoutePolicy> = policies
        .into_values()
        .map(|policy| BackupRoutePolicy {
            model_name: policy.model_name,
            enabled: policy.enabled,
            mode: policy.mode,
            sticky: policy.sticky,
            failover: policy.failover,
            model_fallback: policy.model_fallback,
            targets: policy
                .targets
                .into_iter()
                .filter_map(|t| {
                    provider_name_by_id
                        .get(&t.provider_id)
                        .map(|provider_name| BackupRouteTarget {
                            provider_name: provider_name.clone(),
                            upstream_model: t.upstream_model,
                            enabled: t.enabled,
                            priority: t.priority,
                            weight: t.weight,
                        })
                })
                .collect(),
        })
        .collect();
    route_policies.sort_by(|a, b| a.model_name.cmp(&b.model_name));

    let mut backup_prices = Vec::with_capacity(prices.len());
    for price in prices {
        let provider_name = match price.provider_id {
            Some(pid) => match provider_name_by_id.get(&pid) {
                Some(name) => Some(name.clone()),
                None => continue,
            },
            None => None,
        };
        backup_prices.push(BackupPrice {
            provider_name,
            model_name: price.model_name,
            price_data: price.price.to_json(),
        });
    }

    Ok(ConfigBackupDocument {
        schema_version: BACKUP_SCHEMA_VERSION,
        exported_at_ms: util::now_ms(),
        include_secrets,
        runtime_settings,
        upstreams,
        route_policies,
        prices: backup_prices,
    })
}

pub async fn restore_backup(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let (_, body, _) = match http::read_json_limited::<RestoreConfigReq>(
        req,
        state.config.max_request_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(resp) => return *resp,
    };

    match apply_backup_document(&state, &body.backup, body.dry_run).await {
        Ok(summary) => http::json(StatusCode::OK, &summary),
        Err((status, msg)) => http::json_error(status, msg),
    }
}

fn validate_backup(doc: &ConfigBackupDocument) -> Result<(), String> {
    if doc.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(format!(
            "unsupported backup schema_version {} (expected {BACKUP_SCHEMA_VERSION})",
            doc.schema_version
        ));
    }
    let mut seen_names = HashSet::new();
    for up in &doc.upstreams {
        let name = up.name.trim();
        if name.is_empty() {
            return Err("upstream name cannot be empty".to_string());
        }
        if !seen_names.insert(name.to_ascii_lowercase()) {
            return Err(format!("duplicate upstream name in backup: {name}"));
        }
        if !ALLOWED_PROVIDER_TYPES.contains(&up.provider_type.trim()) {
            return Err(format!(
                "invalid provider_type '{}' for '{name}'",
                up.provider_type
            ));
        }
        if !matches!(
            up.key_selection_strategy.trim(),
            "round_robin" | "sticky_round_robin" | "ordered" | "weighted" | "quota_priority"
        ) {
            return Err(format!(
                "invalid key_selection_strategy '{}' for '{name}'",
                up.key_selection_strategy
            ));
        }
        up.request_overrides
            .validate()
            .map_err(|e| format!("invalid request_overrides for '{name}': {e}"))?;
        if let Some(proxy) = up
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !proxy.contains("****")
        {
            crate::upstream::validate_proxy_url(proxy)
                .map_err(|e| format!("invalid proxy_url for '{name}': {e}"))?;
        }
        if let Some(mult) = up
            .cost_multiplier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parsed = Decimal::from_str(mult)
                .map_err(|_| format!("invalid cost_multiplier '{mult}' for '{name}'"))?;
            if parsed <= Decimal::ZERO || parsed > Decimal::from(100) {
                return Err(format!("cost_multiplier out of range for '{name}'"));
            }
        }
        for ep in &up.endpoints {
            if ep.name.trim().is_empty() {
                return Err(format!("empty endpoint name in upstream '{name}'"));
            }
            upstream_url::normalize_base_url(&ep.base_url)
                .map_err(|e| format!("invalid endpoint URL in upstream '{name}': {e}"))?;
        }
    }
    for policy in &doc.route_policies {
        let model = policy.model_name.trim();
        if model.is_empty() {
            return Err("route policy model_name cannot be empty".to_string());
        }
        if model != "*" && model.contains('*') && !is_valid_wildcard_model_name(model) {
            return Err(format!("invalid wildcard model pattern '{model}'"));
        }
        if !matches!(policy.mode.as_str(), "ordered" | "weighted" | "round_robin") {
            return Err(format!(
                "invalid route mode '{}' for '{model}'",
                policy.mode
            ));
        }
    }
    for price in &doc.prices {
        if price.model_name.trim().is_empty() {
            return Err("price model_name cannot be empty".to_string());
        }
        let card = PriceCard::from_json(&price.price_data)
            .map_err(|e| format!("invalid price_data for '{}': {e}", price.model_name))?;
        card.validate_complete()
            .map_err(|e| format!("incomplete price_data for '{}': {e}", price.model_name))?;
    }
    Ok(())
}

pub async fn apply_backup_document(
    state: &SharedState,
    doc: &ConfigBackupDocument,
    dry_run: bool,
) -> Result<RestoreSummary, (StatusCode, String)> {
    validate_backup(doc).map_err(|e| (StatusCode::BAD_REQUEST, e))?;

    let mut summary = RestoreSummary {
        dry_run,
        ..RestoreSummary::default()
    };
    let now_ms = util::now_ms();

    // 1. Runtime settings
    let supported_rt_keys = [
        "inject_include_usage",
        "encrypted_content_recovery",
        "endpoint_selector_strategy",
        "usage_capture_bytes",
        "usage_capture_tail_bytes",
        "request_log_retention_days",
        "stats_daily_retention_days",
        "outbound_proxy_url",
    ];
    for key in supported_rt_keys {
        let Some(val) = doc.runtime_settings.get(key) else {
            continue;
        };
        if key == "outbound_proxy_url" && val.as_str().is_some_and(|s| s.contains("****")) {
            summary.warnings.push(
                "skipped masked outbound_proxy_url (export with include_secrets=true to migrate proxy credentials)".to_string(),
            );
            continue;
        }
        if !dry_run {
            state
                .runtime_settings
                .update(&state.db, key, val.clone(), now_ms)
                .await
                .map_err(|e| {
                    (
                        StatusCode::BAD_REQUEST,
                        format!("runtime setting '{key}': {e}"),
                    )
                })?;
        }
        summary.runtime_settings_updated += 1;
    }

    // 2. Upstreams (match by name)
    let existing_snap = state
        .caches
        .upstream
        .get(&state.db, &state.config.master_key)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let existing_by_name: HashMap<String, &UpstreamProvider> = existing_snap
        .providers
        .iter()
        .map(|p| (p.name.trim().to_ascii_lowercase(), p))
        .collect();
    let default_group_id = state
        .db
        .list_provider_groups()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .into_iter()
        .find(|g| g.is_default)
        .map(|g| g.id)
        .ok_or_else(|| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "default provider group is missing".to_string(),
            )
        })?;

    let mut resolved_provider_ids: HashMap<String, i64> = existing_snap
        .providers
        .iter()
        .map(|p| (p.name.trim().to_ascii_lowercase(), p.id))
        .collect();

    for up in &doc.upstreams {
        let name = up.name.trim();
        let name_key = name.to_ascii_lowercase();
        let cost_multiplier = up
            .cost_multiplier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| Decimal::from_str(s).ok())
            .filter(|d| *d > Decimal::ZERO && *d != Decimal::ONE);
        let parsed_proxy = match up
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) if s.contains("****") => {
                summary
                    .warnings
                    .push(format!("upstream '{name}': skipped masked proxy_url"));
                None
            }
            Some(s) => Some(s.to_string()),
            None => None,
        };
        let is_oauth = up.provider_type.trim() == crate::codex_oauth::PROVIDER_TYPE;

        if let Some(existing) = existing_by_name.get(&name_key) {
            summary.upstreams_updated += 1;
            let existing_ep_urls: HashSet<String> = existing_snap
                .endpoints_by_provider
                .get(&existing.id)
                .into_iter()
                .flatten()
                .map(|ep| ep.base_url.clone())
                .collect();
            let existing_key_names: HashSet<String> = existing_snap
                .keys_by_provider
                .get(&existing.id)
                .into_iter()
                .flatten()
                .map(|k| k.name.clone())
                .collect();

            if !dry_run {
                let mut updated = (*existing).clone();
                updated.enabled = up.enabled;
                updated.supports_include_usage = up.supports_include_usage;
                updated.websocket_enabled = up.websocket_enabled;
                updated.beta_features = up.beta_features.clone();
                updated.request_overrides = up.request_overrides.clone();
                updated.key_selection_strategy = up.key_selection_strategy.clone();
                updated.max_attempts = up.max_attempts.clamp(1, 10);
                updated.max_concurrency = up.max_concurrency;
                updated.circuit_breaker_enabled = up.circuit_breaker_enabled;
                updated.circuit_breaker_failure_threshold =
                    up.circuit_breaker_failure_threshold.clamp(1, 100);
                updated.circuit_breaker_open_ms =
                    up.circuit_breaker_open_ms.clamp(1_000, 86_400_000);
                updated.circuit_breaker_half_open_success_threshold =
                    up.circuit_breaker_half_open_success_threshold.clamp(1, 20);
                state
                    .db
                    .update_upstream_provider(&updated, now_ms)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let next_proxy = parsed_proxy.or_else(|| existing.proxy_url.clone());
                let opts = UpstreamRequestOptions {
                    timeout_ms: up.request_timeout_ms,
                    endpoint_failover: up.endpoint_failover,
                    proxy_url: next_proxy,
                    cost_multiplier,
                };
                state
                    .db
                    .save_request_options(&state.config.master_key, existing.id, &opts)
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            }

            for ep in &up.endpoints {
                let normalized = upstream_url::normalize_base_url(&ep.base_url)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
                if !existing_ep_urls.contains(&normalized) {
                    if !dry_run {
                        state
                            .db
                            .insert_upstream_endpoint(
                                existing.id,
                                ep.name.trim(),
                                &normalized,
                                ep.enabled,
                                ep.priority.max(0),
                                ep.weight.max(1),
                                now_ms,
                            )
                            .await
                            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    }
                    summary.endpoints_added += 1;
                }
            }
            if !is_oauth {
                for key in &up.keys {
                    let Some(secret) = key
                        .secret
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if !existing_key_names.contains(key.name.trim()) {
                        if !dry_run {
                            state
                                .db
                                .insert_upstream_key(
                                    &state.config.master_key,
                                    existing.id,
                                    key.name.trim(),
                                    secret,
                                    key.enabled,
                                    key.priority.max(0),
                                    key.weight.max(1),
                                    now_ms,
                                )
                                .await
                                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                        }
                        summary.keys_added += 1;
                    }
                }
            }
        } else {
            summary.upstreams_created += 1;
            let mut endpoints = Vec::with_capacity(up.endpoints.len());
            for ep in &up.endpoints {
                let normalized = upstream_url::normalize_base_url(&ep.base_url)
                    .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
                endpoints.push(UpstreamEndpoint {
                    id: 0,
                    provider_id: 0,
                    name: ep.name.trim().to_string(),
                    base_url: normalized,
                    enabled: ep.enabled,
                    priority: ep.priority.max(0),
                    weight: ep.weight.max(1),
                });
            }
            let mut keys = Vec::new();
            if !is_oauth {
                for key in &up.keys {
                    if let Some(secret) = key
                        .secret
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        keys.push(UpstreamKey {
                            id: 0,
                            provider_id: 0,
                            name: key.name.trim().to_string(),
                            secret: secret.to_string(),
                            enabled: key.enabled,
                            priority: key.priority.max(0),
                            weight: key.weight.max(1),
                        });
                    }
                }
                if keys.is_empty() && !up.keys.is_empty() {
                    summary.warnings.push(format!(
                        "upstream '{name}' has no plaintext API keys in backup; please add credentials after restore"
                    ));
                }
            }
            summary.endpoints_added += endpoints.len();
            summary.keys_added += keys.len();
            if !dry_run {
                let provider = UpstreamProvider {
                    request_timeout_ms: up.request_timeout_ms,
                    endpoint_failover: up.endpoint_failover,
                    proxy_url: parsed_proxy,
                    cost_multiplier,
                    id: 0,
                    name: name.to_string(),
                    provider_type: up.provider_type.trim().to_string(),
                    enabled: up.enabled,
                    priority: 100,
                    weight: 1,
                    supports_include_usage: up.supports_include_usage,
                    websocket_enabled: up.websocket_enabled,
                    beta_features: up.beta_features.clone(),
                    request_overrides: up.request_overrides.clone(),
                    key_selection_strategy: up.key_selection_strategy.trim().to_string(),
                    max_attempts: up.max_attempts.clamp(1, 10),
                    max_concurrency: up.max_concurrency,
                    circuit_breaker_enabled: up.circuit_breaker_enabled,
                    circuit_breaker_failure_threshold: up
                        .circuit_breaker_failure_threshold
                        .clamp(1, 100),
                    circuit_breaker_open_ms: up.circuit_breaker_open_ms.clamp(1_000, 86_400_000),
                    circuit_breaker_half_open_success_threshold: up
                        .circuit_breaker_half_open_success_threshold
                        .clamp(1, 20),
                };
                let created = state
                    .db
                    .insert_provider_bundle(
                        ProviderBundle {
                            legacy_route_weighted: false,
                            provider: &provider,
                            groups: &[(default_group_id, None)],
                            endpoints: &endpoints,
                            keys: &keys,
                        },
                        &state.config.master_key,
                        now_ms,
                    )
                    .await
                    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                resolved_provider_ids.insert(name_key, created.id);
            } else {
                // Placeholder virtual ID for dry-run target resolution
                resolved_provider_ids.entry(name_key).or_insert(-1);
            }
        }
    }

    // 3. Route policies
    for policy in &doc.route_policies {
        let model_name = policy.model_name.trim().to_string();
        let mut targets = Vec::new();
        for t in &policy.targets {
            let key = t.provider_name.trim().to_ascii_lowercase();
            if let Some(&provider_id) = resolved_provider_ids.get(&key) {
                targets.push(RouteTarget {
                    provider_id,
                    upstream_model: normalize_target_upstream_model(
                        &model_name,
                        t.upstream_model.as_deref(),
                    ),
                    enabled: t.enabled,
                    priority: t.priority.max(0),
                    weight: t.weight.max(1),
                });
            } else {
                summary.warnings.push(format!(
                    "route '{model_name}': skipped unknown provider '{}'",
                    t.provider_name
                ));
            }
        }
        if !dry_run {
            let route_policy = RoutePolicy {
                model_name: model_name.clone(),
                enabled: policy.enabled,
                mode: policy.mode.clone(),
                sticky: policy.sticky,
                failover: policy.failover,
                model_fallback: policy.model_fallback,
                targets,
            };
            state
                .db
                .save_route_policy(&route_policy)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        summary.routes_saved += 1;
    }

    // 4. Model prices
    for price in &doc.prices {
        let provider_id = match price
            .provider_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(pname) => match resolved_provider_ids.get(&pname.to_ascii_lowercase()) {
                Some(&pid) => Some(pid),
                None => {
                    summary.warnings.push(format!(
                        "price '{}': skipped unknown provider '{pname}'",
                        price.model_name
                    ));
                    continue;
                }
            },
            None => None,
        };
        if !dry_run {
            let json_str = serde_json::to_string(&price.price_data)
                .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
            state
                .db
                .insert_model_price(provider_id, price.model_name.trim(), &json_str, now_ms)
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        summary.prices_upserted += 1;
    }

    if !dry_run {
        state.caches.upstream.invalidate();
        state.caches.api_keys.invalidate_all();
        state.affinity.clear();
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_validation_rejects_bad_schema_and_duplicate_names() {
        let mut doc = ConfigBackupDocument {
            schema_version: 99,
            exported_at_ms: 0,
            include_secrets: false,
            runtime_settings: Map::new(),
            upstreams: vec![],
            route_policies: vec![],
            prices: vec![],
        };
        assert!(validate_backup(&doc).is_err());

        doc.schema_version = BACKUP_SCHEMA_VERSION;
        let sample = BackupUpstream {
            name: "Alpha".into(),
            provider_type: "openai_compatible".into(),
            enabled: true,
            supports_include_usage: true,
            websocket_enabled: false,
            beta_features: vec![],
            request_overrides: RequestOverrides::default(),
            key_selection_strategy: "round_robin".into(),
            max_attempts: 2,
            max_concurrency: None,
            request_timeout_ms: None,
            endpoint_failover: true,
            proxy_url: Some("socks5h://127.0.0.1:1080".into()),
            cost_multiplier: Some("0.5".into()),
            circuit_breaker_enabled: true,
            circuit_breaker_failure_threshold: 3,
            circuit_breaker_open_ms: 30_000,
            circuit_breaker_half_open_success_threshold: 2,
            endpoints: vec![BackupEndpoint {
                name: "main".into(),
                base_url: "https://api.example.com/v1".into(),
                enabled: true,
                priority: 0,
                weight: 1,
            }],
            keys: vec![],
        };
        doc.upstreams = vec![sample.clone()];
        assert!(validate_backup(&doc).is_ok());

        doc.upstreams.push(sample);
        assert!(validate_backup(&doc).is_err());
    }
}
